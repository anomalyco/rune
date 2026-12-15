use super::super::Kind;
use super::bridge::{AndroidSessionStatus, AndroidSourceSpec};
use super::hls::{
    HlsEngineAction, HlsEngineEvent, HlsEngineState, MAX_REDIRECT_HOPS, RedirectError,
    SanitizedRedirect, hls_duration_ms_to_us, is_hls_mime, is_sensitive_redirect_header,
    looks_like_hls_manifest, looks_like_hls_url, sanitize_redirect_target, should_try_hls_fallback,
    step_hls_engine, strip_cross_origin_headers,
};
use super::state::{meta_from_status, normalize_duration_us};
use super::yuv::MAX_VIDEO_DIM;

#[test]
fn hls_url_detection_handles_extensions_queries_fragments_and_local_paths() {
    assert!(looks_like_hls_url("https://cdn.example.com/live/master.m3u8"));
    assert!(looks_like_hls_url("http://cdn.example.com/vod/INDEX.M3U8?token=abc&hd=1#t=10"));
    assert!(looks_like_hls_url("https://cdn.example.com/stream.m3u8;session=42?auth=1"));
    assert!(looks_like_hls_url("file:///sdcard/Download/playlist.m3u8"));
    assert!(looks_like_hls_url("content://com.example.provider/media/live.m3u8"));
    assert!(looks_like_hls_url("/data/user/0/dev.rune.app/cache/stream.m3u8"));
    assert!(looks_like_hls_url("  https://cdn.example.com/a/b/c.m3u8  "));

    // Non-HLS and malformed inputs must not take the direct HLS fast path.
    assert!(!looks_like_hls_url(""));
    assert!(!looks_like_hls_url("   "));
    assert!(!looks_like_hls_url("https://cdn.example.com/video.mp4"));
    assert!(!looks_like_hls_url("https://cdn.example.com/live/stream"));
    assert!(!looks_like_hls_url("https://cdn.example.com/video.mp4?next=master.m3u8"));
    assert!(!looks_like_hls_url("https://cdn.example.com/video.mp4#master.m3u8"));
    assert!(!looks_like_hls_url("https://example.m3u8"));
    assert!(!looks_like_hls_url("https://cdn.example.com/.m3u8"));
    assert!(!looks_like_hls_url("ftp://cdn.example.com/live.m3u8"));
    assert!(!looks_like_hls_url("https://cdn.example.com/live.m3u8\r\nX-Injected: 1"));
    assert!(!looks_like_hls_url("https://cdn.example.com/live.m3u8\r\n"));
    assert!(!looks_like_hls_url("https://cdn.example.com/live.m3u8\0"));
}

#[test]
fn hls_manifest_detection_handles_bom_mime_and_rejects_html_json_and_mp4() {
    assert!(looks_like_hls_manifest(
        None,
        b"#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n",
    ));
    assert!(looks_like_hls_manifest(
        Some("text/plain; charset=utf-8"),
        b"\xEF\xBB\xBF#EXTM3U\r\n#EXT-X-STREAM-INF:BANDWIDTH=800000\r\nlow.m3u8\r\n",
    ));
    assert!(looks_like_hls_manifest(
        Some("application/octet-stream"),
        b"  \r\n\t#EXTM3U\n",
    ));
    assert!(looks_like_hls_manifest(
        Some("application/vnd.apple.mpegurl; charset=utf-8"),
        b"",
    ));
    assert!(looks_like_hls_manifest(Some("application/x-mpegURL"), b""));
    assert!(looks_like_hls_manifest(Some("audio/mpegurl"), b""));

    // Reject HTML error pages, JSON payloads, and MP4 `ftyp` headers even with HLS MIME types.
    assert!(!looks_like_hls_manifest(
        Some("application/vnd.apple.mpegurl"),
        b"<!DOCTYPE html><html><body>403 Forbidden</body></html>",
    ));
    assert!(!looks_like_hls_manifest(
        Some("application/x-mpegurl"),
        b"{\"error\":\"unauthorized\"}",
    ));
    assert!(!looks_like_hls_manifest(
        Some("application/vnd.apple.mpegurl"),
        b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2",
    ));
    assert!(!looks_like_hls_manifest(None, b"#EXTM3U_NOT_A_TAG\n"));
    assert!(!looks_like_hls_manifest(Some("video/mp4"), b""));
    assert!(!looks_like_hls_manifest(None, b""));

    assert!(is_hls_mime("application/vnd.apple.mpegurl"));
    assert!(is_hls_mime("APPLICATION/X-MPEGURL; charset=utf-8"));
    assert!(!is_hls_mime("text/html"));
    assert!(!is_hls_mime("application/json"));
}

#[test]
fn hls_fallback_triggers_only_for_non_m3u8_http_urls_after_extractor_io_error() {
    let ext_less_https = AndroidSourceSpec::Uri("https://edge.example.com/play/channel-1".into());
    let ext_less_http = AndroidSourceSpec::Uri("http://edge.example.com/play/channel-1".into());
    let explicit_m3u8 = AndroidSourceSpec::Uri("https://edge.example.com/master.m3u8".into());
    let content_uri = AndroidSourceSpec::Uri("content://media/external/video/42".into());
    let file_uri = AndroidSourceSpec::Uri("file:///sdcard/clip.mp4".into());
    let local_file = AndroidSourceSpec::FilePath("/sdcard/clip.mp4".into());

    assert!(should_try_hls_fallback(&ext_less_https, true));
    assert!(should_try_hls_fallback(&ext_less_http, true));
    assert!(!should_try_hls_fallback(&ext_less_https, false));
    assert!(!should_try_hls_fallback(&explicit_m3u8, true));
    assert!(!should_try_hls_fallback(&content_uri, true));
    assert!(!should_try_hls_fallback(&file_uri, true));
    assert!(!should_try_hls_fallback(&local_file, true));
}

#[test]
fn redirect_sanitizer_enforces_hop_limit_schemes_no_downgrade_and_cross_origin() {
    // Same-origin relative and default-port redirects keep credentials.
    let rel = sanitize_redirect_target(
        "https://cdn.example.com/live/channel",
        "variants/1080p.m3u8?k=1",
        0,
    )
    .expect("relative redirect should succeed");
    assert_eq!(
        rel,
        SanitizedRedirect {
            url: "https://cdn.example.com/live/variants/1080p.m3u8?k=1".into(),
            cross_origin: false,
        }
    );

    let default_port = sanitize_redirect_target(
        "https://cdn.example.com:443/live/entry",
        "https://CDN.EXAMPLE.COM/live/master.m3u8",
        MAX_REDIRECT_HOPS - 1,
    )
    .expect("5th hop should still be allowed");
    assert!(!default_port.cross_origin);

    // 6th hop (hops_taken == MAX_REDIRECT_HOPS) is rejected.
    assert_eq!(
        sanitize_redirect_target(
            "https://cdn.example.com/a",
            "https://cdn.example.com/b",
            MAX_REDIRECT_HOPS,
        ),
        Err(RedirectError::TooManyHops)
    );

    // HTTPS -> HTTP downgrade is strictly forbidden.
    assert_eq!(
        sanitize_redirect_target(
            "https://cdn.example.com/live",
            "http://cdn.example.com/live.m3u8",
            0,
        ),
        Err(RedirectError::HttpsDowngrade)
    );

    // HTTP -> HTTPS upgrade is allowed and marked cross-origin.
    let upgrade = sanitize_redirect_target(
        "http://cdn.example.com/live",
        "https://cdn.example.com/live.m3u8",
        0,
    )
    .expect("http -> https upgrade should succeed");
    assert!(upgrade.cross_origin);

    // Cross-host and cross-port redirects are flagged cross-origin.
    let cross_host = sanitize_redirect_target(
        "https://origin.example.com/live",
        "//edge2.example.net/hls/master.m3u8",
        1,
    )
    .expect("protocol-relative cross-host redirect should succeed");
    assert_eq!(cross_host.url, "https://edge2.example.net/hls/master.m3u8");
    assert!(cross_host.cross_origin);

    let cross_port = sanitize_redirect_target(
        "https://cdn.example.com/live",
        "https://cdn.example.com:8443/live.m3u8",
        1,
    )
    .expect("port change should succeed as cross-origin");
    assert!(cross_port.cross_origin);

    // Non-HTTP(S) schemes and control characters are rejected.
    assert_eq!(
        sanitize_redirect_target("https://cdn.example.com/live", "file:///etc/passwd", 0),
        Err(RedirectError::UnsupportedScheme)
    );
    assert_eq!(
        sanitize_redirect_target("https://cdn.example.com/live", "javascript:alert(1)", 0),
        Err(RedirectError::UnsupportedScheme)
    );
    assert_eq!(
        sanitize_redirect_target("https://cdn.example.com/live", "https://cdn.example.com/a\r\n", 0),
        Err(RedirectError::InvalidUrl)
    );
}

#[test]
fn cross_origin_redirect_strips_auth_cookie_and_proxy_authorization_only() {
    assert!(is_sensitive_redirect_header("Authorization"));
    assert!(is_sensitive_redirect_header("cookie"));
    assert!(is_sensitive_redirect_header("Proxy-Authorization"));
    assert!(!is_sensitive_redirect_header("User-Agent"));
    assert!(!is_sensitive_redirect_header("X-Playback-Token"));

    let headers = vec![
        ("Authorization".into(), "Bearer secret".into()),
        ("Cookie".into(), "sid=xyz".into()),
        ("Proxy-Authorization".into(), "Basic abc".into()),
        ("User-Agent".into(), "RunePlayer/1.0".into()),
        ("Referer".into(), "https://app.example.com/".into()),
    ];
    let stripped = strip_cross_origin_headers(&headers);
    assert_eq!(
        stripped,
        vec![
            ("User-Agent".into(), "RunePlayer/1.0".into()),
            ("Referer".into(), "https://app.example.com/".into()),
        ]
    );
}

#[test]
fn live_hls_duration_maps_non_positive_ms_to_zero_us_and_infinity_meta() {
    assert_eq!(hls_duration_ms_to_us(-1), 0);
    assert_eq!(hls_duration_ms_to_us(0), 0);
    assert_eq!(hls_duration_ms_to_us(90_500), 90_500_000);

    assert!(normalize_duration_us(hls_duration_ms_to_us(-1)).is_infinite());
    assert_eq!(normalize_duration_us(hls_duration_ms_to_us(42_000)), 42.0);

    let live_status = AndroidSessionStatus {
        ready: true,
        duration_us: hls_duration_ms_to_us(-1),
        width: 1280,
        height: 720,
        has_audio: true,
        ..Default::default()
    };
    let meta = meta_from_status(&live_status, Kind::Video).expect("live HLS meta should succeed");
    assert!(meta.duration.is_infinite());
    assert_eq!(meta.size, Some((1280, 720)));
    assert!(meta.sound);
}

#[test]
fn hls_engine_defers_ready_on_zero_size_prepared_until_video_size_changed() {
    let mut state = HlsEngineState::Idle;
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::StartPrepare { video_enabled: true }),
        HlsEngineAction::BeginPrepare
    );

    // NuPlayer frequently fires `onPrepared` with `0x0` before the first HLS segment decodes.
    assert_eq!(
        step_hls_engine(
            &mut state,
            HlsEngineEvent::Prepared { width: 0, height: 0, duration_ms: -1 },
        ),
        HlsEngineAction::None
    );
    assert_eq!(state, HlsEngineState::AwaitingVideoSize { duration_us: 0, pending_play: false });

    // Spurious `0x0` size callback keeps waiting; a pending play request is remembered without
    // touching PlaybackParams prematurely.
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::VideoSizeChanged { width: 0, height: 0 }),
        HlsEngineAction::None
    );
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::SetRate(1.0)),
        HlsEngineAction::None
    );
    assert_eq!(state, HlsEngineState::AwaitingVideoSize { duration_us: 0, pending_play: true });

    // Real dimensions arrive -> configure ImageReader and mark ready.
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::VideoSizeChanged { width: 1280, height: 720 }),
        HlsEngineAction::ConfigureImageReader { width: 1280, height: 720, mark_ready: true }
    );
    assert_eq!(
        state,
        HlsEngineState::Ready {
            width: 1280,
            height: 720,
            duration_us: 0,
            playing: true,
            seeking: false,
        }
    );
}

#[test]
fn hls_engine_handles_mid_stream_abr_resize_and_rejects_oversized_frames() {
    let mut state = HlsEngineState::Idle;
    step_hls_engine(&mut state, HlsEngineEvent::StartPrepare { video_enabled: true });
    assert_eq!(
        step_hls_engine(
            &mut state,
            HlsEngineEvent::Prepared { width: 640, height: 360, duration_ms: 120_000 },
        ),
        HlsEngineAction::ConfigureImageReader { width: 640, height: 360, mark_ready: true }
    );
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::SetRate(1.0)),
        HlsEngineAction::StartAndApplySpeed(1.0)
    );

    // Duplicate dimensions do not recreate the ImageReader.
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::VideoSizeChanged { width: 640, height: 360 }),
        HlsEngineAction::None
    );

    // ABR step-up recreates ImageReader without re-marking ready.
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::VideoSizeChanged { width: 1920, height: 1080 }),
        HlsEngineAction::ConfigureImageReader { width: 1920, height: 1080, mark_ready: false }
    );
    assert_eq!(
        state,
        HlsEngineState::Ready {
            width: 1920,
            height: 1080,
            duration_us: 120_000_000,
            playing: true,
            seeking: false,
        }
    );

    // Pathological dimensions fail and release all handles.
    assert_eq!(
        step_hls_engine(
            &mut state,
            HlsEngineEvent::VideoSizeChanged { width: MAX_VIDEO_DIM + 1, height: 1080 },
        ),
        HlsEngineAction::ReleaseAll
    );
    assert_eq!(state, HlsEngineState::Failed);
}

#[test]
fn hls_engine_avoids_zero_speed_params_supports_background_pause_and_idempotent_close() {
    let mut state = HlsEngineState::Idle;
    step_hls_engine(&mut state, HlsEngineEvent::StartPrepare { video_enabled: false });
    assert_eq!(
        step_hls_engine(
            &mut state,
            HlsEngineEvent::Prepared { width: 0, height: 0, duration_ms: 60_000 },
        ),
        HlsEngineAction::MarkAudioReady
    );

    // Setting rate 0 while already paused must be a no-op (never invoke PlaybackParams).
    assert_eq!(step_hls_engine(&mut state, HlsEngineEvent::SetRate(0.0)), HlsEngineAction::None);

    // Starting playback applies speed; setting rate 0 pauses via MediaPlayer.pause().
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::SetRate(1.5)),
        HlsEngineAction::StartAndApplySpeed(1.5)
    );
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::SetRate(0.0)),
        HlsEngineAction::PausePlayer
    );

    // Resume, seek, complete, and background-pause transitions.
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::SetRate(1.0)),
        HlsEngineAction::StartAndApplySpeed(1.0)
    );
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::SeekStart(15_000_000)),
        HlsEngineAction::BeginSeek(15_000_000)
    );
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::SeekComplete),
        HlsEngineAction::FinishSeek
    );
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::BackgroundPause),
        HlsEngineAction::PausePlayer
    );
    assert_eq!(
        state,
        HlsEngineState::BackgroundPaused {
            width: 0,
            height: 0,
            duration_us: 60_000_000,
            resume_playing: true,
        }
    );
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::SetRate(1.0)),
        HlsEngineAction::StartAndApplySpeed(1.0)
    );
    assert_eq!(
        step_hls_engine(&mut state, HlsEngineEvent::Completion),
        HlsEngineAction::MarkEnded
    );

    // Close is deterministic and idempotent; all post-close events are no-ops.
    assert_eq!(step_hls_engine(&mut state, HlsEngineEvent::Close), HlsEngineAction::ReleaseAll);
    assert_eq!(state, HlsEngineState::Closed);
    assert_eq!(step_hls_engine(&mut state, HlsEngineEvent::Close), HlsEngineAction::None);
    assert_eq!(step_hls_engine(&mut state, HlsEngineEvent::SetRate(1.0)), HlsEngineAction::None);
    assert_eq!(step_hls_engine(&mut state, HlsEngineEvent::Error), HlsEngineAction::None);
}
