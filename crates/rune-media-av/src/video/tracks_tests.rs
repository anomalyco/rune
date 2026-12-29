use super::{MediaSource, MediaStream, Player, PlayerState, TrackSource};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[test]
fn track_source_conversions_and_header_redaction() {
    let from_str: TrackSource = "video.mp4".into();
    assert_eq!(from_str.source(), &MediaSource::File(PathBuf::from("video.mp4")));

    let from_string: TrackSource = String::from("https://example.com/v.mp4").into();
    assert_eq!(from_string.source(), &MediaSource::Url("https://example.com/v.mp4".into()));

    let from_path: TrackSource = Path::new("audio.m4a").into();
    assert_eq!(from_path.source(), &MediaSource::File(PathBuf::from("audio.m4a")));

    let from_pathbuf: TrackSource = PathBuf::from("audio.wav").into();
    assert_eq!(from_pathbuf.source(), &MediaSource::File(PathBuf::from("audio.wav")));

    let stream = MediaStream::from_bytes(Arc::from(&b"data"[..]), "audio/wav", "wav");
    let from_stream: TrackSource = stream.clone().into();
    assert_eq!(from_stream.source(), &MediaSource::Stream(stream));

    let req = Player::request("https://cdn.example.com/a.m4a")
        .header("Authorization", "Bearer super-secret-token");
    let from_req: TrackSource = req.into();
    let dbg = format!("{from_req:?}");
    assert!(dbg.contains("Authorization"));
    assert!(!dbg.contains("super-secret-token"), "Debug must redact header values: {dbg}");
}

#[test]
fn player_tracks_exposes_both_sources_and_starts_muted() {
    let single = Player::file("video.mp4");
    assert_eq!(single.audio_source(), None);

    let paired = Player::tracks("video.mp4", "audio.m4a");
    assert_eq!(paired.source(), &MediaSource::File(PathBuf::from("video.mp4")));
    assert_eq!(paired.audio_source(), Some(&MediaSource::File(PathBuf::from("audio.m4a"))));
    assert!(!paired.is_audio());
    assert!(!paired.is_video_only());
    assert!(crate::lock::lock(&paired.shared.ctl).muted);

    #[cfg(target_arch = "wasm32")]
    assert!(matches!(paired.state(), PlayerState::Failed(_)));
    #[cfg(target_os = "android")]
    {
        assert!(!matches!(paired.state(), PlayerState::Failed(_)));
        let hls = Player::tracks("https://example.com/v.mp4", "https://example.com/a.m3u8");
        assert!(matches!(hls.state(), PlayerState::Failed(_)));
    }
}

#[test]
fn player_tracks_rejects_live_byte_streams_on_either_leg() {
    let (live_v, _wv) = MediaStream::live("video/mp2t", "ts");
    let p1 = Player::tracks(live_v, "audio.m4a");
    assert!(matches!(p1.state(), PlayerState::Failed(_)));

    let (live_a, _wa) = MediaStream::live("audio/aac", "aac");
    let p2 = Player::tracks("video.mp4", live_a);
    assert!(matches!(p2.state(), PlayerState::Failed(_)));
}

#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "windows", feature = "windows-media"),
))]
#[test]
fn player_tracks_headless_open_combines_meta_and_fails_on_missing_audio() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures");
    let video = dir.join("rgbw.mp4");
    let audio = dir.join("silence.wav");
    let missing = dir.join("does-not-exist.wav");

    let ok = Player::tracks(video.as_path(), audio.as_path());
    ok.shared.open_now();
    assert!(matches!(ok.state(), PlayerState::Ready), "state: {:?}", ok.state());
    assert!(ok.natural_size().is_some());
    assert!(ok.duration().is_some_and(|d| d > 0.0));
    assert!(crate::lock::lock(&ok.shared.ctl).meta.is_some_and(|m| m.sound));

    let bad = Player::tracks(video.as_path(), missing.as_path());
    bad.shared.open_now();
    assert!(matches!(bad.state(), PlayerState::Failed(_)), "state: {:?}", bad.state());
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
fn windows_player_tracks_rejects_audio_headers_and_remote_hls() {
    let p1 = Player::tracks(
        "https://example.com/v.mp4",
        Player::request("https://example.com/a.m4a").header("Authorization", "Bearer x"),
    );
    assert!(matches!(p1.state(), PlayerState::Failed(_)));

    let p2 = Player::tracks("https://example.com/v.mp4", "https://example.com/a.m3u8");
    assert!(matches!(p2.state(), PlayerState::Failed(_)));
}
