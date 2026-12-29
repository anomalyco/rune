//! Android audio-track enumeration, MIME-to-codec normalization, and selection sync.
//!
//! Pure Rust and free of JNI calls so unit tests exercise discovery, selection, pending switches,
//! rollback on decoder failure, `video_only`, audio-only, and paired-source exclusions on every
//! host target.

use super::super::audio_track::{AudioTrackInfo, clean_opt};
use super::super::{Control, Kind};
use super::bridge::{AndroidActiveAudioTrack, AndroidAudioTrack};

/// Per-session tracking for Android audio-track discovery and pending switches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct AndroidAudioTrackSync {
    pub(super) read_done: bool,
    pub(super) applied_gen: u64,
    pub(super) awaiting_switch: bool,
}

/// Minimal session interface used by [`sync`] so unit tests can drive it without JNI.
pub(super) trait AudioTrackSession {
    fn audio_tracks(&self) -> (Vec<AndroidAudioTrack>, AndroidActiveAudioTrack);
    fn active_audio_track(&self) -> AndroidActiveAudioTrack;
    fn select_audio_track(&self, id: u64) -> bool;
}

#[cfg(target_os = "android")]
impl AudioTrackSession for dyn super::bridge::AndroidPlayerSession + '_ {
    fn audio_tracks(&self) -> (Vec<AndroidAudioTrack>, AndroidActiveAudioTrack) {
        super::bridge::AndroidPlayerSession::audio_tracks(self)
    }

    fn active_audio_track(&self) -> AndroidActiveAudioTrack {
        super::bridge::AndroidPlayerSession::active_audio_track(self)
    }

    fn select_audio_track(&self, id: u64) -> bool {
        super::bridge::AndroidPlayerSession::select_audio_track(self, id)
    }
}

/// Maps an Android `MediaFormat.KEY_MIME` audio MIME type to a short lowercase codec name.
pub(super) fn android_mime_codec(mime: &str) -> Option<String> {
    let lower = mime.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let mapped = match lower.as_str() {
        "audio/mp4a-latm" | "audio/aac" | "audio/aac-adts" => "aac",
        "audio/mpeg" => "mp3",
        "audio/mpeg-l1" => "mp1",
        "audio/mpeg-l2" => "mp2",
        "audio/opus" => "opus",
        "audio/vorbis" => "vorbis",
        "audio/flac" => "flac",
        "audio/alac" => "alac",
        "audio/ac3" => "ac3",
        "audio/eac3" | "audio/eac3-joc" => "eac3",
        "audio/ac4" => "ac4",
        "audio/vnd.dts" | "audio/vnd.dts.hd" | "audio/vnd.dts.uhd" => "dts",
        "audio/raw" => "pcm",
        "audio/3gpp" => "amr-nb",
        "audio/amr-wb" => "amr-wb",
        "audio/g711-alaw" | "audio/g711-mlaw" => "g711",
        other => {
            let stripped =
                other.strip_prefix("audio/x-").or_else(|| other.strip_prefix("audio/"))?;
            return (!stripped.is_empty()).then(|| stripped.to_owned());
        }
    };
    Some(mapped.to_owned())
}

/// Converts a raw [`AndroidAudioTrack`] reported by `RuneMediaPlayer` into [`AudioTrackInfo`].
pub(super) fn to_audio_track_info(raw: AndroidAudioTrack) -> AudioTrackInfo {
    AudioTrackInfo {
        id: raw.id,
        label: raw.label.and_then(clean_opt),
        language: raw.language.and_then(clean_opt),
        channels: raw.channels.filter(|&ch| ch > 0),
        codec: android_mime_codec(&raw.mime),
        is_default: raw.is_default,
        ..AudioTrackInfo::default()
    }
}

/// Reads audio tracks once after a session becomes ready, dispatches pending
/// `Player::select_audio_track` requests, and reconciles settled or rolled-back switches.
pub(super) fn sync<S: AudioTrackSession + ?Sized>(
    c: &mut Control,
    state: &mut AndroidAudioTrackSync,
    session: &S,
    is_paired: bool,
) {
    if c.video_only || c.kind == Kind::Audio || is_paired || c.failed() {
        return;
    }

    let mut force_apply = false;
    if !state.read_done {
        state.read_done = true;
        let (raw_tracks, raw_active) = session.audio_tracks();
        let tracks: Vec<AudioTrackInfo> = raw_tracks.into_iter().map(to_audio_track_info).collect();
        let active = match raw_active {
            AndroidActiveAudioTrack::Track(id) => Some(id),
            AndroidActiveAudioTrack::None | AndroidActiveAudioTrack::Pending => None,
        };
        c.set_audio_tracks(tracks, active);
        force_apply = c.audio_tracks.requested.is_some() && c.audio_tracks.requested != active;
    }

    if (force_apply || c.audio_tracks.request_gen != state.applied_gen)
        && let Some(id) = c.audio_tracks.requested
    {
        state.applied_gen = c.audio_tracks.request_gen;
        if session.select_audio_track(id) {
            state.awaiting_switch = true;
            c.set_active_audio_track(Some(id));
        } else {
            state.awaiting_switch = false;
            match session.active_audio_track() {
                AndroidActiveAudioTrack::Track(actual) => {
                    c.set_active_audio_track(Some(actual));
                }
                AndroidActiveAudioTrack::None => {
                    c.set_active_audio_track(None);
                }
                AndroidActiveAudioTrack::Pending => {
                    state.awaiting_switch = true;
                }
            }
            return;
        }
    } else if c.audio_tracks.request_gen != state.applied_gen {
        state.applied_gen = c.audio_tracks.request_gen;
    }

    if state.awaiting_switch {
        match session.active_audio_track() {
            AndroidActiveAudioTrack::Pending => {}
            AndroidActiveAudioTrack::Track(actual) => {
                state.awaiting_switch = false;
                c.set_active_audio_track(Some(actual));
            }
            AndroidActiveAudioTrack::None => {
                state.awaiting_switch = false;
                c.set_active_audio_track(None);
            }
        }
    }
}
