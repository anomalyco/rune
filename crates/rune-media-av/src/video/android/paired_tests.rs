use super::super::phases::{Event, Item, step};
use super::super::{Control, Kind, MediaSource, MediaStream, Meta, PlayerState};
use super::bridge::{AndroidSessionStatus, AndroidSourceSpec};
use super::paired::{
    PAIRED_HLS_UNSUPPORTED_ERROR, is_hls_source, resolve_paired_audio, validate_paired_syntax,
};
use super::state::{AndroidMediaHost, meta_from_status, run_android_turn};
use crate::native_surface::Orient;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn validate_paired_syntax_accepts_direct_sources_and_per_leg_headers() {
    let v_url = MediaSource::Url("https://cdn.example.com/video.mp4?sig=1".into());
    let a_url = MediaSource::Url("https://cdn.example.com/audio.m4a?sig=2".into());
    let v_hdr = vec![("Authorization".into(), "Bearer v".into())];
    let a_hdr = vec![("Authorization".into(), "Bearer a".into())];
    assert!(validate_paired_syntax(&v_url, &v_hdr, &a_url, &a_hdr).is_ok());

    let v_file = MediaSource::File(PathBuf::from("/sdcard/v.mp4"));
    let a_content = MediaSource::Url("content://media/external/audio/7".into());
    assert!(validate_paired_syntax(&v_file, &[], &a_content, &[]).is_ok());

    let v_stream = MediaSource::Stream(MediaStream::from_bytes(Arc::from([1u8, 2]), "video/mp4", "mp4"));
    let a_stream = MediaSource::Stream(MediaStream::from_bytes(Arc::from([3u8, 4]), "audio/mp4", "m4a"));
    assert!(validate_paired_syntax(&v_stream, &[], &a_stream, &[]).is_ok());
}

#[test]
fn validate_paired_syntax_rejects_hls_live_empty_and_bad_audio_headers() {
    let v_ok = MediaSource::Url("https://cdn.example.com/video.mp4".into());
    let a_ok = MediaSource::Url("https://cdn.example.com/audio.m4a".into());
    let hls_url = MediaSource::Url("https://cdn.example.com/master.m3u8?token=1".into());
    let hls_file = MediaSource::File(PathBuf::from("/sdcard/audio.M3U8"));

    assert!(is_hls_source(&hls_url));
    assert!(is_hls_source(&hls_file));
    assert!(!is_hls_source(&v_ok));

    assert_eq!(
        validate_paired_syntax(&hls_url, &[], &a_ok, &[]),
        Err(PAIRED_HLS_UNSUPPORTED_ERROR.to_owned())
    );
    assert_eq!(
        validate_paired_syntax(&v_ok, &[], &hls_url, &[]),
        Err(PAIRED_HLS_UNSUPPORTED_ERROR.to_owned())
    );
    assert_eq!(
        validate_paired_syntax(&v_ok, &[], &hls_file, &[]),
        Err(PAIRED_HLS_UNSUPPORTED_ERROR.to_owned())
    );

    let bad_hdr = vec![("Authorization".into(), "top-secret\r\nX-Inject: 1".into())];
    let err = validate_paired_syntax(&v_ok, &[], &a_ok, &bad_hdr).unwrap_err();
    assert!(!err.contains("top-secret"), "audio header value must never leak: {err}");

    let empty = MediaSource::Stream(MediaStream::from_bytes(Arc::from([]), "audio/mp4", "m4a"));
    assert!(validate_paired_syntax(&v_ok, &[], &empty, &[]).is_err());

    let (live, _w) = MediaStream::live("audio/aac", "aac");
    assert!(validate_paired_syntax(&v_ok, &[], &MediaSource::Stream(live), &[]).is_err());

    let bad_scheme = MediaSource::Url("javascript://alert(1)".into());
    assert!(validate_paired_syntax(&v_ok, &[], &bad_scheme, &[]).is_err());
}

#[test]
fn resolve_paired_audio_checks_hls_and_missing_files() {
    let v_ok = MediaSource::Url("https://cdn.example.com/v.mp4".into());
    let a_stream = MediaSource::Stream(MediaStream::from_bytes(Arc::from([9u8]), "audio/mp4", "m4a"));
    assert!(matches!(
        resolve_paired_audio(&v_ok, &a_stream, &[]),
        Ok(AndroidSourceSpec::Stream(_))
    ));

    let a_hls = MediaSource::Url("https://cdn.example.com/a.m3u8".into());
    assert_eq!(
        resolve_paired_audio(&v_ok, &a_hls, &[]),
        Err(PAIRED_HLS_UNSUPPORTED_ERROR.to_owned())
    );

    let missing = MediaSource::File(PathBuf::from("definitely-missing-paired-audio-13415.m4a"));
    assert!(resolve_paired_audio(&v_ok, &missing, &[]).is_err());
}

#[derive(Default)]
struct MockPairedHost {
    open: bool,
    stopped: usize,
    audio_leg: Option<MediaSource>,
    audio_headers: Vec<(String, String)>,
    opened_audio: Option<AndroidSourceSpec>,
    status: AndroidSessionStatus,
    rates: Vec<f32>,
    seeks: Vec<(f64, bool)>,
    restarts: Vec<f32>,
    next_frame: Option<(u32, f64)>,
    pushed: Vec<(u32, u64)>,
}

impl AndroidMediaHost for MockPairedHost {
    type Frame = u32;

    fn has_session(&self) -> bool {
        self.open
    }

    fn start_session(
        &mut self,
        _source: &AndroidSourceSpec,
        _headers: &[(String, String)],
        _kind: Kind,
        _muted: bool,
        _volume: f32,
    ) -> Result<(), String> {
        if let Some(audio) = &self.audio_leg {
            let video = MediaSource::Url("https://cdn.example.com/v.mp4".into());
            let resolved = resolve_paired_audio(&video, audio, &self.audio_headers)?;
            self.opened_audio = Some(resolved);
        }
        self.open = true;
        Ok(())
    }

    fn stop_session(&mut self) {
        self.open = false;
        self.stopped += 1;
    }

    fn item(&self) -> Item {
        if let Some(err) = &self.status.error {
            Item::Failed(err.clone())
        } else if self.status.ready {
            Item::Ready
        } else {
            Item::Loading
        }
    }

    fn meta(&self) -> Option<Meta> {
        if !self.status.ready || self.status.error.is_some() {
            return None;
        }
        meta_from_status(&self.status, Kind::Video).ok()
    }

    fn set_muted(&mut self, _muted: bool) {}
    fn set_volume(&mut self, _volume: f32) {}

    fn seek_to(&mut self, at: f64, exact: bool, _rate: f32) {
        self.seeks.push((at, exact));
        self.status.position_us = (at * 1_000_000.0) as i64;
        self.status.ended = false;
    }

    fn set_rate(&mut self, rate: f32) {
        self.rates.push(rate);
    }

    fn restart(&mut self, rate: f32) {
        self.restarts.push(rate);
        self.status.position_us = 0;
        self.status.ended = false;
    }

    fn current_time(&self) -> f64 {
        (self.status.position_us as f64) / 1_000_000.0
    }

    fn seeking(&self) -> bool {
        self.status.seeking
    }

    fn ended(&self) -> bool {
        self.status.ended
    }

    fn take_frame(&mut self) -> Option<Result<(u32, Orient, f64), String>> {
        self.next_frame.take().map(|(f, pts)| Ok((f, Orient::UP, pts)))
    }

    fn push_frame(&mut self, frame: u32, _orient: Orient, frame_id: u64) -> Result<(), String> {
        self.pushed.push((frame, frame_id));
        Ok(())
    }
}

#[test]
fn paired_turn_fails_whole_player_when_audio_leg_cannot_open_or_fails_mid_stream() {
    let now = rune_core::time::now();
    let v_src = MediaSource::Url("https://cdn.example.com/v.mp4".into());

    let mut ctl = Control { kind: Kind::Video, muted: true, ..Control::default() };
    let mut bad_host = MockPairedHost {
        audio_leg: Some(MediaSource::File(PathBuf::from("missing-audio-leg-13415.m4a"))),
        ..Default::default()
    };
    assert!(!run_android_turn(&mut ctl, &v_src, &[], &mut bad_host, now, true));
    assert!(matches!(ctl.state(), PlayerState::Failed(_)));
    assert!(!bad_host.open);

    // Valid open followed by audio-driven duration, rate, seek, loop, and mid-stream failure.
    let mut ctl = Control { kind: Kind::Video, muted: true, looping: true, ..Control::default() };
    let _ = step(&mut ctl, Event::Play);
    let mut host = MockPairedHost {
        audio_leg: Some(MediaSource::Url("https://cdn.example.com/a.m4a".into())),
        status: AndroidSessionStatus {
            ready: true,
            duration_us: 10_000_000, // audio leg is 10 s (longer than 6 s video)
            width: 640,
            height: 360,
            fps: 30.0,
            has_audio: true,
            ..Default::default()
        },
        next_frame: Some((1, 6.0)),
        ..Default::default()
    };
    assert!(run_android_turn(&mut ctl, &v_src, &[], &mut host, now, true));
    assert!(matches!(host.opened_audio, Some(AndroidSourceSpec::Uri(_))));
    assert_eq!(ctl.duration, Some(10.0));
    assert_eq!(ctl.meta.map(|m| m.sound), Some(true));
    assert_eq!(host.pushed.len(), 1);
    assert_eq!(host.rates.last().copied(), Some(1.0));

    // Shorter video holds last frame while audio advances to 8.5 s without ending.
    host.status.position_us = 8_500_000;
    assert!(run_android_turn(&mut ctl, &v_src, &[], &mut host, now + Duration::from_millis(16), true));
    assert_eq!(host.pushed.len(), 1);
    assert!(!ctl.ended());

    // Rate change and seek apply cleanly through the shared session.
    ctl.rate = 1.5;
    let _ = step(&mut ctl, Event::Seek { to: 2.0, exact: true });
    assert!(run_android_turn(&mut ctl, &v_src, &[], &mut host, now + Duration::from_millis(32), true));
    assert_eq!(host.seeks.last().copied(), Some((2.0, true)));
    assert_eq!(host.rates.last().copied(), Some(1.5));

    // Audio leg reaches EOS while looping -> restarts shared session.
    host.next_frame = Some((2, 2.0));
    assert!(run_android_turn(&mut ctl, &v_src, &[], &mut host, now + Duration::from_millis(48), true));
    host.status.position_us = 10_000_000;
    host.status.ended = true;
    assert!(run_android_turn(&mut ctl, &v_src, &[], &mut host, now + Duration::from_millis(64), true));
    assert_eq!(host.restarts.last().copied(), Some(1.5));

    // Mid-playback audio leg error tears down the entire session.
    host.status.error = Some("audio decoder failed".into());
    assert!(!run_android_turn(&mut ctl, &v_src, &[], &mut host, now + Duration::from_millis(80), true));
    assert!(matches!(ctl.state(), PlayerState::Failed(ref msg) if msg == "audio decoder failed"));
    assert!(host.stopped >= 1);
}
