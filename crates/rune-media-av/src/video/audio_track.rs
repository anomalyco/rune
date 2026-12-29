//! Audio-track introspection and switching API for [`Player`].
//!
//! Tracks are discovered once a [`Player`] opens on backends that support switching (macOS and iOS
//! via AVFoundation, Windows via Media Foundation, Linux via GStreamer `playbin3`/`playbin`, and
//! Android via `MediaExtractor` for single-source video clips). Backends that do not yet support
//! audio-track switching (web and feature-off or unsupported targets) report an empty list, `None`,
//! and `false` rather than inventing an anonymous track.

#![forbid(unsafe_code)]

use super::{Player, Shared, backend};
use crate::lock::lock;
use std::sync::Weak;

/// Metadata for one selectable audio track in a [`Player`].
///
/// Additional fields may be added over time (`#[non_exhaustive]`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AudioTrackInfo {
    /// Stable identifier for this track within the opened clip, passed to
    /// [`Player::select_audio_track`].
    pub id: u64,
    /// Human-readable track title or display label when reported by the container or backend.
    pub label: Option<String>,
    /// Language tag (typically BCP 47 or ISO 639, such as `"en"`, `"ja"`, or `"eng"`) when
    /// reported by the container or backend.
    pub language: Option<String>,
    /// Channel count (for example `2` for stereo or `6` for 5.1) when exposed by the backend.
    pub channels: Option<u32>,
    /// Short codec name (for example `"aac"`, `"mp3"`, `"opus"`, `"ac3"`, `"flac"`, or `"pcm"`)
    /// when exposed by the backend.
    pub codec: Option<String>,
    /// Short lowercase codec profile (for example `"lc"`, `"he-aac"`, or `"he-aac-v2"`) when
    /// exposed by the container or backend.
    pub profile: Option<String>,
    /// Short channel-layout label (for example `"mono"`, `"stereo"`, `"5.1"`, or `"7.1"`) when
    /// explicitly reported by the container or backend (never guessed from channel count alone).
    pub channel_layout: Option<String>,
    /// Sample rate in Hz (for example `44100` or `48000`) when exposed by the container or backend.
    pub sample_rate: Option<u32>,
    /// Average or estimated bitrate in bits per second when exposed by the container or backend.
    pub bitrate: Option<u64>,
    /// Whether the container or backend marks this track as the default selection.
    pub is_default: bool,
}

/// Shared audio-track list and selection intent stored inside [`super::Control`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct AudioTrackState {
    pub(super) tracks: Vec<AudioTrackInfo>,
    pub(super) active: Option<u64>,
    /// Latest track ID requested via [`Player::select_audio_track`], kept across park/unpark and
    /// backend player rebuilds.
    pub(super) requested: Option<u64>,
    /// Monotonic counter bumped whenever `requested` changes so backends apply pending switches.
    pub(super) request_gen: u64,
}

impl AudioTrackState {
    /// Replaces the discovered track list and resolves the active track ID.
    /// Returns `true` when the visible `tracks` list or `active` ID changed.
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "ios", feature = "ios-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            test,
        )),
        allow(dead_code)
    )]
    pub(super) fn set_tracks(&mut self, tracks: Vec<AudioTrackInfo>, active: Option<u64>) -> bool {
        let has = |id: u64| tracks.iter().any(|t| t.id == id);
        let next_active = active
            .filter(|&id| has(id))
            .or_else(|| self.requested.filter(|&id| has(id)))
            .or_else(|| tracks.iter().find(|t| t.is_default).map(|t| t.id))
            .or_else(|| tracks.first().map(|t| t.id));
        if self.tracks == tracks && self.active == next_active {
            return false;
        }
        self.tracks = tracks;
        self.active = next_active;
        true
    }

    /// Updates the reported active track ID when it is `None` or present in `tracks`.
    /// Returns `true` when `active` changed.
    #[cfg_attr(
        not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "ios", feature = "ios-media"),
            all(target_os = "windows", feature = "windows-media"),
            target_os = "linux",
            test,
        )),
        allow(dead_code)
    )]
    pub(super) fn set_active(&mut self, active: Option<u64>) -> bool {
        let next = active.filter(|&id| self.tracks.iter().any(|t| t.id == id));
        if self.active == next {
            return false;
        }
        self.active = next;
        true
    }
}

impl Player {
    /// Returns the selectable audio tracks discovered for this clip once opened.
    ///
    /// Tracks are populated asynchronously when the backend opens the clip (not by
    /// [`MediaInfo::probe`](super::MediaInfo::probe), because streams such as HLS and GStreamer
    /// discover tracks only during playback open). When the track list becomes available or
    /// changes, [`set_waker`](Self::set_waker) and windows drawing the clip are woken.
    ///
    /// - **macOS and iOS (`AVFoundation`):** lists options from the `AVMediaCharacteristicAudible`
    ///   selection group (MP4/MOV/HLS), falling back to `AVPlayerItem.tracks` for multi-audio
    ///   files without an alternate group.
    /// - **Windows (Media Foundation):** lists audio streams from `IMFSourceReader` with
    ///   `MF_SD_STREAM_NAME`, `MF_SD_LANGUAGE`, channel count, and codec when present.
    /// - **Linux (GStreamer):** lists audio streams from `playbin3`'s `stream-collection` message
    ///   (with title, language, channel count, codec, and default flag), falling back to
    ///   `n-audio` indices on legacy `playbin`.
    /// - **Android (`MediaExtractor`):** lists audio tracks for single-source video clips with
    ///   MIME-derived codec, `KEY_LANGUAGE`, optional `track-name`/`title` label when exposed by
    ///   the extractor, channel count, and `KEY_IS_DEFAULT`. HLS playlists (routed to Android's
    ///   framework `MediaPlayer`), paired [`Player::tracks`], audio-only [`Player::audio`], and
    ///   failed clips return an empty `Vec`.
    /// - **Web (`wasm32`), [`Player::video_only`], and unsupported targets:** returns an empty
    ///   `Vec` (`HTMLMediaElement.audioTracks` is disabled by default in Chrome and Firefox).
    pub fn audio_tracks(&self) -> Vec<AudioTrackInfo> {
        if self.shared.video_only {
            return Vec::new();
        }
        lock(&self.shared.ctl).audio_tracks.tracks.clone()
    }

    /// Returns the ID of the currently active audio track, or `None` before the clip opens, when
    /// the clip has no audio tracks, for [`Player::video_only`], or on backends without
    /// audio-track switching.
    pub fn active_audio_track(&self) -> Option<u64> {
        if self.shared.video_only {
            return None;
        }
        lock(&self.shared.ctl).audio_tracks.active
    }

    /// Switches playback to the audio track identified by `id` (from
    /// [`audio_tracks`](Self::audio_tracks)) while keeping the current playback position and
    /// play/pause state.
    ///
    /// To silence audio without selecting another track, call [`set_muted`](Self::set_muted)`(true)`
    /// (or construct [`Player::video_only`]); AVFoundation's audible selection groups commonly
    /// disallow empty selection.
    ///
    /// Returns `true` when `id` matches a known track and the switch is accepted (or is already
    /// active); returns `false` when `id` is unknown, the clip has failed, the player is
    /// [`Player::video_only`], or the backend does not expose audio-track switching. If an
    /// asynchronous backend switch fails (for example a missing decoder), the backend restores
    /// [`active_audio_track`](Self::active_audio_track) and wakes
    /// [`set_waker`](Self::set_waker).
    pub fn select_audio_track(&self, id: u64) -> bool {
        if self.shared.video_only {
            return false;
        }
        {
            let mut c = lock(&self.shared.ctl);
            if c.failed() || !c.audio_tracks.tracks.iter().any(|t| t.id == id) {
                return false;
            }
            if c.audio_tracks.active == Some(id)
                && c.audio_tracks.requested.is_none_or(|req| req == id)
            {
                return true;
            }
            c.audio_tracks.requested = Some(id);
            c.audio_tracks.active = Some(id);
            c.audio_tracks.request_gen = c.audio_tracks.request_gen.wrapping_add(1);
            c.generation = c.generation.wrapping_add(1);
        }
        backend::apply(&self.shared);
        self.shared.settle(true);
        true
    }
}

/// Publishes a newly discovered audio-track list from a background worker thread.
/// Call with no clip locks held.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn publish(weak: &Weak<Shared>, tracks: Vec<AudioTrackInfo>, active: Option<u64>) {
    let Some(shared) = weak.upgrade() else { return };
    if lock(&shared.ctl).set_audio_tracks(tracks, active) {
        shared.settle(true);
    }
}

/// Publishes an updated active audio track ID from a background worker thread.
/// Call with no clip locks held.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn publish_active(weak: &Weak<Shared>, active: Option<u64>) {
    let Some(shared) = weak.upgrade() else { return };
    if lock(&shared.ctl).set_active_audio_track(active) {
        shared.settle(true);
    }
}

/// Trims whitespace and drops empty metadata strings.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
        test,
    )),
    allow(dead_code)
)]
pub(super) fn clean_opt(s: String) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == s.len() {
        Some(s)
    } else {
        Some(trimmed.to_owned())
    }
}

/// Maps a big-endian CoreMedia / ISO BMFF audio FourCC to a short lowercase codec name.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        test,
    )),
    allow(dead_code)
)]
pub(super) fn fourcc_codec(code: u32) -> Option<String> {
    let bytes = code.to_be_bytes();
    let known = match &bytes {
        b"aac " | b"mp4a" | b"aach" | b"aacp" | b"aacl" | b"aace" | b"aacf" | b"aacg" => {
            Some("aac")
        }
        b"ac-3" => Some("ac3"),
        b"ec-3" => Some("eac3"),
        b"alac" => Some("alac"),
        b"flac" | b"fLaC" => Some("flac"),
        b"opus" | b"Opus" => Some("opus"),
        b".mp3" | b"mp3 " => Some("mp3"),
        b"lpcm" | b"sowt" | b"twos" | b"in24" | b"in32" | b"fl32" | b"fl64" => Some("pcm"),
        b"vorb" => Some("vorbis"),
        b"dtsc" | b"dtsh" | b"dtsl" | b"dtse" => Some("dts"),
        _ => None,
    };
    if let Some(name) = known {
        return Some(name.to_owned());
    }
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        let s = std::str::from_utf8(&bytes).ok()?.trim().to_ascii_lowercase();
        (!s.is_empty()).then_some(s)
    } else {
        None
    }
}

/// Maps a GStreamer audio caps structure name (plus optional `mpegversion` / `layer`) to a short
/// lowercase codec name.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn gst_caps_codec(
    name: &str,
    mpegversion: Option<i32>,
    layer: Option<i32>,
) -> Option<String> {
    let mapped = match name {
        "audio/mpeg" => match (mpegversion, layer) {
            (Some(1), Some(3)) => "mp3",
            (Some(1), Some(2)) => "mp2",
            (Some(2 | 4), _) => "aac",
            _ => "mpeg",
        },
        "audio/x-opus" => "opus",
        "audio/x-vorbis" => "vorbis",
        "audio/x-flac" => "flac",
        "audio/x-alac" => "alac",
        "audio/x-ac3" => "ac3",
        "audio/x-eac3" => "eac3",
        "audio/x-dts" => "dts",
        "audio/x-raw" => "pcm",
        "audio/x-wma" => "wma",
        "audio/x-true-hd" => "truehd",
        other => {
            let stripped = other.strip_prefix("audio/x-").or_else(|| other.strip_prefix("audio/"))?;
            return (!stripped.is_empty()).then(|| stripped.to_ascii_lowercase());
        }
    };
    Some(mapped.to_owned())
}
