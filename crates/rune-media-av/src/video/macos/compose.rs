//! Pairs a separate video and audio [`MediaSource`] into one synchronized `AVMutableComposition`
//! so `AVQueuePlayer`, `AVPlayerLooper`, `AVPlayerItemVideoOutput`, seeking, rate, and PiP share
//! one native AVFoundation clock and transport.

#![allow(unsafe_code)]

use super::asset;
use super::stream::{self, StreamHandle};
use crate::video::{Kind, MediaSource};
use rune_objc::Retained;
use rune_objc::av_foundation::{
    AVAsset, AVMediaTypeAudio, AVMediaTypeVideo, AVMutableComposition,
};
use rune_objc::core_media::CMTimeRange;
use rune_objc::foundation::NSString;

/// `kCMPersistentTrackID_Invalid`: asks AVFoundation to pick a fresh track ID.
const INVALID_TRACK_ID: i32 = 0;

/// Fast validation run when a paired `Player::tracks` handle is created on macOS/iOS.
pub(super) fn validate_paired(video: &MediaSource, audio: &MediaSource) -> Option<String> {
    if video.is_live() || audio.is_live() {
        return Some(stream::LIVE_UNSUPPORTED_ERROR.to_owned());
    }
    if asset::is_hls_source(video) || asset::is_hls_source(audio) {
        let os = if cfg!(target_os = "ios") { "iOS" } else { "macOS" };
        return Some(format!(
            "paired HLS (.m3u8) tracks aren't supported on {os} (AVMutableComposition requires direct media containers)"
        ));
    }
    if let Some(err) = asset::unsupported_format(video, Kind::Video) {
        return Some(err);
    }
    asset::unsupported_format(audio, Kind::Audio)
}

/// Builds a single `AVMutableComposition` containing the first video track of `video` and the
/// first audio track of `audio`, keeping any in-memory [`StreamHandle`]s alive for both legs.
///
/// When the audio leg has a finite positive duration shorter than the video leg, the inserted
/// video range is trimmed to the audio duration so audio ending drives `Ended` and `duration()`
/// matches. When the video leg is shorter, the full video range is inserted and the surface holds
/// the last decoded frame until audio ends.
pub(super) fn compose_tracks(
    video: &MediaSource,
    video_headers: &[(String, String)],
    audio: &MediaSource,
    audio_headers: &[(String, String)],
) -> Result<(Retained<AVAsset>, Vec<StreamHandle>), String> {
    if let Some(err) = validate_paired(video, audio) {
        return Err(err);
    }
    let mut video_asset = asset::asset(video, video_headers)?;
    let mut audio_asset = asset::asset(audio, audio_headers)?;

    // SAFETY: `AVMediaTypeVideo` and `AVMediaTypeAudio` are immutable static `NSString *` globals.
    let (video_type_raw, audio_type_raw) = unsafe { (AVMediaTypeVideo, AVMediaTypeAudio) };
    // SAFETY: checked by `NSString::retain_ptr` for null.
    let video_type = unsafe { NSString::retain_ptr(video_type_raw) }
        .ok_or_else(|| "AVMediaTypeVideo unavailable".to_owned())?;
    // SAFETY: checked by `NSString::retain_ptr` for null.
    let audio_type = unsafe { NSString::retain_ptr(audio_type_raw) }
        .ok_or_else(|| "AVMediaTypeAudio unavailable".to_owned())?;

    // SAFETY: `video_type_raw` is the valid static `AVMediaTypeVideo` constant.
    let video_track = unsafe { asset::first_track(&video_asset, video_type_raw) }
        .ok_or_else(|| "video source has no playable video track".to_owned())?;
    // SAFETY: `audio_type_raw` is the valid static `AVMediaTypeAudio` constant.
    let audio_track = unsafe { asset::first_track(&audio_asset, audio_type_raw) }
        .ok_or_else(|| "audio source has no playable audio track".to_owned())?;

    let audio_range = audio_track.time_range();
    let mut video_range = video_track.time_range();
    let audio_dur = asset::seconds(audio_range.duration);
    let video_dur = asset::seconds(video_range.duration);
    if audio_dur.is_finite() && audio_dur > 0.0 && video_dur.is_finite() && video_dur > audio_dur {
        video_range = CMTimeRange::new(video_range.start, audio_range.duration);
    }

    let comp = AVMutableComposition::new()
        .ok_or_else(|| "AVMutableComposition allocation failed".to_owned())?;
    let comp_video = comp
        .add_mutable_track_with_media_type(&video_type, INVALID_TRACK_ID)
        .ok_or_else(|| "failed to add video track to AVMutableComposition".to_owned())?;
    let comp_audio = comp
        .add_mutable_track_with_media_type(&audio_type, INVALID_TRACK_ID)
        .ok_or_else(|| "failed to add audio track to AVMutableComposition".to_owned())?;

    let zero = asset::zero();
    comp_video.insert_time_range(video_range, &video_track, zero).map_err(|e| {
        e.map_or_else(
            || "failed to insert video track into composition".to_owned(),
            |e| format!("failed to insert video track: {}", e.localized_description()),
        )
    })?;
    comp_video.set_preferred_transform(video_track.preferred_transform());

    comp_audio.insert_time_range(audio_range, &audio_track, zero).map_err(|e| {
        e.map_or_else(
            || "failed to insert audio track into composition".to_owned(),
            |e| format!("failed to insert audio track: {}", e.localized_description()),
        )
    })?;

    let mut handles = Vec::with_capacity(2);
    if let Some(h) = video_asset.take_handle() {
        handles.push(h);
    }
    if let Some(h) = audio_asset.take_handle() {
        handles.push(h);
    }
    // SAFETY: `AVMutableComposition` is a subclass of `AVAsset`.
    let composed: Retained<AVAsset> = unsafe { comp.cast() };
    Ok((composed, handles))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(name: &str) -> MediaSource {
        MediaSource::File(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures").join(name),
        )
    }

    #[test]
    fn composes_separate_video_and_audio_fixtures() {
        let video = fixture("rgbw.mp4");
        let audio = fixture("silence.wav");
        let (comp, handles) = compose_tracks(&video, &[], &audio, &[]).expect("compose tracks");
        assert!(handles.is_empty());
        // SAFETY: static AVFoundation `AVMediaType*` constants.
        let has_video = unsafe { asset::first_track(&comp, AVMediaTypeVideo) }.is_some();
        assert!(has_video);
        assert!(asset::has_sound(&comp));
        let dur = asset::asset_duration(&comp);
        assert!(dur.is_finite() && dur > 0.0, "unexpected duration: {dur}");
    }

    #[test]
    fn rejects_hls_and_missing_audio_leg() {
        let video = fixture("rgbw.mp4");
        let hls = MediaSource::Url("https://example.com/live.m3u8".into());
        assert!(compose_tracks(&video, &[], &hls, &[]).is_err());
        assert!(compose_tracks(&hls, &[], &fixture("silence.wav"), &[]).is_err());
        assert!(compose_tracks(&video, &[], &fixture("does-not-exist.wav"), &[]).is_err());
    }
}
