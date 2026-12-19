use super::{HLS_UNSUPPORTED_ERROR, Target, is_remote_hls_url};
use crate::video::{MediaSource, Player, PlayerState};
use std::path::PathBuf;

fn assert_remote_rejected_as_hls(url: &str) {
    assert!(is_remote_hls_url(url), "expected remote HLS detection for {url:?}");
    match Target::from_source(&MediaSource::Url(url.to_owned())) {
        Err(err) => assert_eq!(err, HLS_UNSUPPORTED_ERROR, "url={url:?}"),
        Ok(_) => panic!("expected Target::from_source to reject {url:?}"),
    }
}

#[test]
fn target_rejects_remote_hls_urls_case_insensitively_before_query_or_fragment() {
    for url in [
        "https://example.com/live/index.m3u8",
        "http://example.com/vod/master.m3u8",
        "https://example.com/live/index.m3u8?token=abc",
        "https://example.com/live/index.m3u8#t=10",
        "https://example.com/live/index.m3u8?token=abc#t=10",
        "https://example.com/live/INDEX.M3U8?token=abc",
        "https://example.com/live/Stream.M3u8;session=7?k=v",
    ] {
        assert_remote_rejected_as_hls(url);
    }
}

#[test]
fn target_accepts_remote_non_hls_urls() {
    for url in [
        "https://example.com/video.mp4",
        "https://example.com/video.webm",
        "https://example.com/live/index.m3u8.txt",
        "https://example.com/video.mp4?next=index.m3u8",
        "https://example.com/video.mp4#index.m3u8",
        "https://example.com/dir.m3u8/video.mp4",
        "https://example.com/.m3u8",
        "https://example.m3u8",
    ] {
        assert!(!is_remote_hls_url(url), "expected non-HLS for {url:?}");
        assert!(
            matches!(Target::from_source(&MediaSource::Url(url.to_owned())), Ok(Target::Remote(_))),
            "expected Target::Remote for {url:?}",
        );
    }
}

#[test]
fn target_still_rejects_local_and_non_http_m3u8() {
    let local = Target::from_source(&MediaSource::File(PathBuf::from(r"C:\media\playlist.m3u8")));
    match local {
        Err(err) => assert!(err.contains("unsupported local media file type"), "err={err:?}"),
        Ok(_) => panic!("expected local .m3u8 rejection"),
    }

    let file_url = Target::from_source(&MediaSource::Url("file:///C:/media/playlist.m3u8".into()));
    match file_url {
        Err(err) => assert!(err.contains("unsupported local media file type"), "err={err:?}"),
        Ok(_) => panic!("expected file:// .m3u8 rejection"),
    }

    assert!(!is_remote_hls_url("ftp://example.com/live/index.m3u8"));
    let ftp = Target::from_source(&MediaSource::Url("ftp://example.com/live/index.m3u8".into()));
    match ftp {
        Err(err) => assert!(err.starts_with("unsupported URL:"), "err={err:?}"),
        Ok(_) => panic!("expected ftp:// rejection"),
    }
}

#[test]
fn player_url_fails_fast_for_remote_hls_on_windows() {
    let hls = Player::url("https://example.com/live/INDEX.M3U8?token=abc");
    assert_eq!(hls.state(), PlayerState::Failed(HLS_UNSUPPORTED_ERROR.to_owned()));

    let mp4 = Player::url("https://example.com/clip.mp4");
    assert!(!matches!(mp4.state(), PlayerState::Failed(_)), "state={:?}", mp4.state());
}
