use super::audio_track::{AudioTrackInfo, clean_opt, fourcc_codec, gst_caps_codec};
use super::{MediaSource, Player};
use crate::lock::lock;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn track(id: u64, label: &str, lang: &str, is_default: bool) -> AudioTrackInfo {
    AudioTrackInfo {
        id,
        label: Some(label.into()),
        language: Some(lang.into()),
        channels: Some(2),
        codec: Some("aac".into()),
        is_default,
        ..AudioTrackInfo::default()
    }
}

#[test]
fn empty_and_video_only_players_report_no_audio_tracks() {
    let player = Player::file("does-not-exist-audio-tracks.mp4");
    assert!(player.audio_tracks().is_empty());
    assert_eq!(player.active_audio_track(), None);
    assert!(!player.select_audio_track(0));

    let vo = Player::video_only(MediaSource::from("does-not-exist-vo.mp4"));
    assert!(!lock(&vo.shared.ctl).set_audio_tracks(vec![track(1, "English", "en", true)], Some(1)));
    assert!(vo.audio_tracks().is_empty());
    assert_eq!(vo.active_audio_track(), None);
    assert!(!vo.select_audio_track(1));
}

#[test]
fn listing_selection_noop_and_waker_notifications() {
    let player = Player::file("does-not-exist-multi-audio.mp4");
    if lock(&player.shared.ctl).failed() {
        // Unsupported/feature-off builds start in Failed; verify select stays false.
        assert!(!player.select_audio_track(1));
        return;
    }
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    player.set_waker(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    let base_wakes = wakes.load(Ordering::SeqCst);

    let tracks = vec![
        track(10, "Japanese", "ja", true),
        track(20, "English", "en", false),
    ];
    assert!(lock(&player.shared.ctl).set_audio_tracks(tracks.clone(), None));
    player.shared.settle(true);
    assert_eq!(player.audio_tracks(), tracks);
    assert_eq!(player.active_audio_track(), Some(10));
    let after_list = wakes.load(Ordering::SeqCst);
    assert!(after_list > base_wakes, "publishing tracks must wake the registered waker");

    // Re-publishing identical tracks is a no-op.
    assert!(!lock(&player.shared.ctl).set_audio_tracks(tracks, Some(10)));

    // Selecting the already-active track succeeds without bumping request_gen.
    let gen_before = lock(&player.shared.ctl).audio_tracks.request_gen;
    assert!(player.select_audio_track(10));
    assert_eq!(lock(&player.shared.ctl).audio_tracks.request_gen, gen_before);

    // Unknown ID is rejected.
    assert!(!player.select_audio_track(999));
    assert_eq!(player.active_audio_track(), Some(10));

    // Selecting the second track updates active, bumps request_gen, and wakes.
    assert!(player.select_audio_track(20));
    assert_eq!(player.active_audio_track(), Some(20));
    assert_eq!(lock(&player.shared.ctl).audio_tracks.requested, Some(20));
    assert_ne!(lock(&player.shared.ctl).audio_tracks.request_gen, gen_before);
    assert!(wakes.load(Ordering::SeqCst) > after_list, "selecting a track must wake");

    // Backend rollback updates active when a switch fails.
    assert!(lock(&player.shared.ctl).set_active_audio_track(Some(10)));
    assert_eq!(player.active_audio_track(), Some(10));

    // Failed clips refuse selection.
    lock(&player.shared.ctl).fail("boom".into());
    assert!(!player.select_audio_track(20));
}

#[test]
fn codec_and_string_helpers_normalize_common_formats() {
    assert_eq!(fourcc_codec(u32::from_be_bytes(*b"aac ")).as_deref(), Some("aac"));
    assert_eq!(fourcc_codec(u32::from_be_bytes(*b"mp4a")).as_deref(), Some("aac"));
    assert_eq!(fourcc_codec(u32::from_be_bytes(*b"ac-3")).as_deref(), Some("ac3"));
    assert_eq!(fourcc_codec(u32::from_be_bytes(*b"ec-3")).as_deref(), Some("eac3"));
    assert_eq!(fourcc_codec(u32::from_be_bytes(*b"fLaC")).as_deref(), Some("flac"));
    assert_eq!(fourcc_codec(u32::from_be_bytes(*b".mp3")).as_deref(), Some("mp3"));
    assert_eq!(fourcc_codec(u32::from_be_bytes(*b"lpcm")).as_deref(), Some("pcm"));
    assert_eq!(fourcc_codec(0), None);

    assert_eq!(gst_caps_codec("audio/mpeg", Some(4), None).as_deref(), Some("aac"));
    assert_eq!(gst_caps_codec("audio/mpeg", Some(1), Some(3)).as_deref(), Some("mp3"));
    assert_eq!(gst_caps_codec("audio/x-opus", None, None).as_deref(), Some("opus"));
    assert_eq!(gst_caps_codec("audio/x-raw", None, None).as_deref(), Some("pcm"));
    assert_eq!(gst_caps_codec("video/x-h264", None, None), None);

    assert_eq!(clean_opt("   ".into()), None);
    assert_eq!(clean_opt("  English ".into()).as_deref(), Some("English"));
}
