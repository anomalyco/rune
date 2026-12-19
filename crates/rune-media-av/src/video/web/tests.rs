use super::state::*;
use crate::video::phases::{Event, Item, step};
use crate::video::{Control, Kind, MediaSource, Meta, PlayerState};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Command {
    Create { url: String, kind: Kind, muted: bool, volume: f32 },
    Drop,
    SetMuted(bool),
    SetVolume(f32),
    Seek { at: f64, exact: bool },
    SetRate(f32),
    Restart(f32),
    PrimePlay(f32),
    CancelPrimePlay,
    ArmRvfc,
    UploadFrame { frame_id: u64, pts: f64 },
}

pub(super) struct FakeMediaHost {
    exists: bool,
    kind: Kind,
    ready_state: u16,
    duration: f64,
    size: (u32, u32),
    current_time: f64,
    ended: bool,
    seeking: bool,
    error: Option<(u16, String)>,
    rvfc_token: u64,
    rvfc_media_time: Option<f64>,
    event_token: u64,
    tracker: FrameUploadTracker,
    fail_create: Option<String>,
    fail_upload: Option<String>,
    pub(super) commands: Vec<Command>,
}

#[allow(dead_code)]
impl FakeMediaHost {
    pub(super) fn new(kind: Kind, rvfc_supported: bool) -> Self {
        Self {
            exists: false,
            kind,
            ready_state: 0,
            duration: f64::NAN,
            size: (0, 0),
            current_time: 0.0,
            ended: false,
            seeking: false,
            error: None,
            rvfc_token: 0,
            rvfc_media_time: None,
            event_token: 0,
            tracker: FrameUploadTracker::new(rvfc_supported),
            fail_create: None,
            fail_upload: None,
            commands: Vec::new(),
        }
    }

    fn load_metadata(&mut self, duration: f64, size: (u32, u32)) {
        self.ready_state = HAVE_METADATA;
        self.duration = duration;
        self.size = size;
    }

    fn load_first_frame(&mut self) {
        self.ready_state = HAVE_CURRENT_DATA;
        self.event_token += 1;
    }

    fn emit_rvfc(&mut self, media_time: f64) {
        self.ready_state = HAVE_CURRENT_DATA;
        self.current_time = media_time;
        self.rvfc_token += 1;
        self.rvfc_media_time = Some(media_time);
        self.seeking = false;
    }

    fn emit_seeked(&mut self, at: f64) {
        self.ready_state = HAVE_CURRENT_DATA;
        self.current_time = at;
        self.ended = false;
        self.seeking = false;
        self.event_token += 1;
    }

    fn upload_count(&self) -> usize {
        self.commands.iter().filter(|c| matches!(c, Command::UploadFrame { .. })).count()
    }
}

impl WebMediaHost for FakeMediaHost {
    fn has_element(&self) -> bool {
        self.exists
    }

    fn create_element(&mut self, url: &str, kind: Kind, muted: bool, volume: f32) -> Result<(), String> {
        if let Some(err) = &self.fail_create {
            return Err(err.clone());
        }
        self.exists = true;
        self.kind = kind;
        self.commands.push(Command::Create { url: url.to_owned(), kind, muted, volume });
        Ok(())
    }

    fn drop_element(&mut self) {
        if self.exists {
            self.exists = false;
            self.commands.push(Command::Drop);
        }
    }

    fn item(&mut self, kind: Kind) -> Item {
        item_from_dom(
            self.error.as_ref().map(|(c, m)| (*c, m.as_str())),
            self.ready_state,
            self.duration,
            self.size.0,
            self.size.1,
            kind,
        )
    }

    fn meta(&self, kind: Kind) -> Option<Meta> {
        parse_metadata(self.duration, self.size.0, self.size.1, kind)
    }

    fn set_muted(&mut self, muted: bool) {
        self.commands.push(Command::SetMuted(muted));
    }

    fn set_volume(&mut self, volume: f32) {
        self.commands.push(Command::SetVolume(volume));
    }

    fn seek_to(&mut self, at: f64, exact: bool) {
        self.ended = false;
        self.seeking = true;
        self.commands.push(Command::Seek { at, exact });
    }

    fn set_rate(&mut self, rate: f32) {
        self.commands.push(Command::SetRate(rate));
    }

    fn restart(&mut self, rate: f32) {
        self.current_time = 0.0;
        self.ended = false;
        self.commands.push(Command::Restart(rate));
    }

    fn prime_play(&mut self, rate: f32) {
        self.commands.push(Command::PrimePlay(rate));
    }

    fn cancel_prime_play(&mut self) {
        self.commands.push(Command::CancelPrimePlay);
    }

    fn current_time(&self) -> f64 {
        self.current_time
    }

    fn seeking(&self) -> bool {
        self.seeking
    }

    fn ended(&self) -> bool {
        self.ended
    }

    fn arm_video_frame(&mut self) {
        self.commands.push(Command::ArmRvfc);
    }

    fn maybe_push_frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String> {
        let Some(pts) = self.tracker.should_upload(FrameSample {
            ready_state: self.ready_state,
            width: self.size.0,
            height: self.size.1,
            rvfc_token: self.rvfc_token,
            rvfc_media_time: self.rvfc_media_time,
            event_token: self.event_token,
            current_time: self.current_time,
        }) else {
            return Ok(None);
        };
        if let Some(err) = &self.fail_upload {
            return Err(err.clone());
        }
        let frame_id = next_id();
        self.tracker.mark_uploaded(self.rvfc_token, self.event_token, pts);
        self.commands.push(Command::UploadFrame { frame_id, pts });
        Ok(Some(pts))
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video"))))]
#[test]
fn validate_source_accepts_urls_and_relative_assets_and_rejects_headers_and_local_paths() {
    assert_eq!(
        validate_source(&MediaSource::Url("https://cdn.example.com/clip.mp4".into()), &[], Kind::Video),
        Ok("https://cdn.example.com/clip.mp4".into())
    );
    assert_eq!(
        validate_source(&MediaSource::Url("blob:https://example.com/abc".into()), &[], Kind::Video),
        Ok("blob:https://example.com/abc".into())
    );
    assert_eq!(
        validate_source(&MediaSource::File(PathBuf::from("sounds/tap.m4a")), &[], Kind::Audio),
        Ok("sounds/tap.m4a".into())
    );
    assert_eq!(
        validate_source(&MediaSource::File(PathBuf::from("/media/clip.mp4")), &[], Kind::Video),
        Ok("/media/clip.mp4".into())
    );

    // Custom HTTP headers must fail loudly without leaking secret header values.
    let secret = "Bearer super-secret-token";
    let err = validate_source(
        &MediaSource::Url("https://cdn.example.com/clip.mp4".into()),
        &[("Authorization".into(), secret.into())],
        Kind::Video,
    )
    .unwrap_err();
    assert!(err.contains("header"), "error must explain header restriction: {err}");
    assert!(!err.contains(secret), "error must never leak header values: {err}");

    // file:// URLs and Windows drive paths are rejected.
    let err = validate_source(&MediaSource::Url("file:///tmp/clip.mp4".into()), &[], Kind::Video).unwrap_err();
    assert!(err.contains("file://"), "{err}");
    let err = validate_source(&MediaSource::File(PathBuf::from("C:\\clips\\a.mp4")), &[], Kind::Video).unwrap_err();
    assert!(err.contains("local filesystem"), "{err}");
    assert!(validate_source(&MediaSource::Url("   ".into()), &[], Kind::Video).is_err());
    assert_eq!(validate_source(&MediaSource::Url("é/猫.mp4".into()), &[], Kind::Video), Ok("é/猫.mp4".into()));
}

#[test]
fn map_media_error_covers_html5_codes_and_appends_details() {
    assert!(map_media_error(1, "").contains("aborted"));
    assert!(map_media_error(2, "").contains("network"));
    assert!(map_media_error(3, "").contains("decoding"));
    assert!(map_media_error(4, "").contains("CORS"));
    assert!(map_media_error(99, "").contains("failed"));
    assert_eq!(
        map_media_error(4, "DEMUXER_ERROR_COULD_NOT_OPEN"),
        "media source or format is not supported (or blocked by CORS): DEMUXER_ERROR_COULD_NOT_OPEN"
    );
}

#[test]
fn parse_metadata_handles_video_audio_and_invalid_values() {
    assert_eq!(parse_metadata(f64::NAN, 640, 360, Kind::Video), None);
    assert_eq!(parse_metadata(-1.0, 640, 360, Kind::Video), None);
    assert_eq!(parse_metadata(10.0, 0, 360, Kind::Video), None);
    assert_eq!(parse_metadata(10.0, 640, 0, Kind::Video), None);
    assert_eq!(
        parse_metadata(12.5, 1920, 1080, Kind::Video),
        Some(Meta { duration: 12.5, size: Some((1920, 1080)), frame: None, sound: true })
    );
    assert_eq!(
        parse_metadata(3.25, 0, 0, Kind::Audio),
        Some(Meta { duration: 3.25, size: None, frame: None, sound: true })
    );
    // Live streams report +Infinity duration.
    assert_eq!(
        parse_metadata(f64::INFINITY, 1280, 720, Kind::Video),
        Some(Meta { duration: f64::INFINITY, size: Some((1280, 720)), frame: None, sound: true })
    );
}

#[test]
fn classify_and_apply_play_errors() {
    assert_eq!(classify_play_error("AbortError", "interrupted"), PlayErrorAction::Ignore);
    assert_eq!(classify_play_error("NotAllowedError", "autoplay"), PlayErrorAction::Pause);
    assert!(matches!(classify_play_error("NotSupportedError", "bad codec"), PlayErrorAction::Fail(_)));

    let mut c = Control::default();
    c.open(Ok(Meta { duration: 5.0, size: Some((320, 180)), frame: None, sound: true }));
    step(&mut c, Event::Play);
    assert_eq!(c.state(), PlayerState::Playing);
    // AbortError leaves playback untouched.
    assert!(!apply_play_error(&mut c, PlayErrorAction::Ignore));
    assert_eq!(c.state(), PlayerState::Playing);
    // NotAllowedError cleanly pauses so a later user gesture can retry, sets autoplay_blocked,
    // and bumps generation so wakers fire.
    let gen_before = c.generation;
    assert!(apply_play_error(&mut c, PlayErrorAction::Pause));
    assert_eq!(c.state(), PlayerState::Ready);
    assert!(c.autoplay_blocked);
    assert_eq!(c.generation, gen_before + 1);
    // Repeated NotAllowedError while already paused is a no-op.
    assert!(!apply_play_error(&mut c, PlayErrorAction::Pause));
    assert_eq!(c.generation, gen_before + 1);
    // NotSupportedError transitions to Failed and clears autoplay_blocked.
    assert!(apply_play_error(&mut c, PlayErrorAction::Fail("unsupported".into())));
    assert_eq!(c.state(), PlayerState::Failed("unsupported".into()));
    assert!(!c.autoplay_blocked);
}

#[test]
fn audio_cross_origin_kind_support_and_autoplay_blocked_clear_on_controls() {
    assert_eq!(element_cross_origin(Kind::Video), Some("anonymous"));
    assert_eq!(element_cross_origin(Kind::Audio), None);

    assert!(check_kind_supported(Kind::Audio, false).is_ok());
    assert!(check_kind_supported(Kind::Audio, true).is_ok());
    assert!(check_kind_supported(Kind::Video, true).is_ok());
    let err = check_kind_supported(Kind::Video, false).unwrap_err();
    assert!(
        err.contains("web-video") && err.contains("web-audio"),
        "{err}"
    );

    let trigger_block = |c: &mut Control| {
        step(c, Event::Play);
        assert!(apply_play_error(c, PlayErrorAction::Pause));
        assert!(c.autoplay_blocked);
        assert_eq!(c.state(), PlayerState::Ready);
    };

    let mut c = Control {
        kind: Kind::Audio,
        muted: false,
        ..Control::default()
    };
    c.open(Ok(Meta {
        duration: 10.0,
        size: None,
        frame: None,
        sound: true,
    }));

    // play() clears autoplay_blocked and bumps generation.
    trigger_block(&mut c);
    let g = c.generation;
    step(&mut c, Event::Play);
    assert!(!c.autoplay_blocked);
    assert_eq!(c.generation, g + 1);
    assert_eq!(c.state(), PlayerState::Playing);

    // pause() clears autoplay_blocked even while already paused, and a second pause does not bump.
    assert!(apply_play_error(&mut c, PlayErrorAction::Pause));
    assert!(c.autoplay_blocked);
    let g = c.generation;
    step(&mut c, Event::Pause);
    assert!(!c.autoplay_blocked);
    assert_eq!(c.generation, g + 1);
    step(&mut c, Event::Pause);
    assert_eq!(c.generation, g + 1);

    // seek() and seek_fast() clear autoplay_blocked.
    for exact in [true, false] {
        trigger_block(&mut c);
        let g = c.generation;
        step(&mut c, Event::Seek { to: 2.0, exact });
        assert!(!c.autoplay_blocked);
        assert_eq!(c.generation, g + 1);
    }
}

#[test]
fn frame_upload_tracker_skips_redundant_uploads_when_paused_or_unchanged() {
    let sample = |ready_state, rvfc_token, rvfc_media_time, event_token, current_time| FrameSample {
        ready_state,
        width: 640,
        height: 360,
        rvfc_token,
        rvfc_media_time,
        event_token,
        current_time,
    };
    let mut tracker = FrameUploadTracker::new(true);
    // Before HAVE_CURRENT_DATA: no upload.
    assert_eq!(tracker.should_upload(sample(HAVE_METADATA, 0, None, 0, 0.0)), None);
    // First decoded frame uploads once.
    let pts = tracker.should_upload(sample(HAVE_CURRENT_DATA, 0, None, 1, 0.0));
    assert_eq!(pts, Some(0.0));
    tracker.mark_uploaded(0, 1, 0.0);
    // Repeated pulls with no new rVFC or event token skip GPU upload.
    assert_eq!(tracker.should_upload(sample(HAVE_CURRENT_DATA, 0, None, 1, 0.0)), None);
    assert_eq!(tracker.should_upload(sample(HAVE_CURRENT_DATA, 0, None, 1, 0.0)), None);
    // New rVFC frame uploads with its mediaTime.
    assert_eq!(tracker.should_upload(sample(HAVE_CURRENT_DATA, 1, Some(0.033), 1, 0.04)), Some(0.033));
    tracker.mark_uploaded(1, 1, 0.033);
    // Same rVFC token skips upload.
    assert_eq!(tracker.should_upload(sample(HAVE_CURRENT_DATA, 1, Some(0.033), 1, 0.04)), None);
    // Seeked event bumps event_token and uploads.
    assert_eq!(tracker.should_upload(sample(HAVE_CURRENT_DATA, 1, Some(0.033), 2, 4.5)), Some(4.5));
    tracker.mark_uploaded(1, 2, 4.5);
    assert_eq!(tracker.should_upload(sample(HAVE_CURRENT_DATA, 1, Some(0.033), 2, 4.5)), None);

    // Fallback without rVFC tracks currentTime changes and still skips when paused.
    let mut fallback = FrameUploadTracker::new(false);
    assert_eq!(fallback.should_upload(sample(HAVE_CURRENT_DATA, 0, None, 0, 0.0)), Some(0.0));
    fallback.mark_uploaded(0, 0, 0.0);
    assert_eq!(fallback.should_upload(sample(HAVE_CURRENT_DATA, 0, None, 0, 0.0)), None);
    assert_eq!(fallback.should_upload(sample(HAVE_CURRENT_DATA, 0, None, 0, 0.05)), Some(0.05));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video"))))]
#[test]
fn video_lifecycle_play_pause_seek_loop_end_and_zero_paused_uploads() {
    let source = MediaSource::Url("https://cdn.example.com/demo.mp4".into());
    let mut c = Control::default();
    let mut host = FakeMediaHost::new(Kind::Video, true);
    let t0 = rune_core::time::now();

    // 1. First pull creates the detached <video> element and stays loading.
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Loading);
    assert!(matches!(host.commands.first(), Some(Command::Create { kind: Kind::Video, muted: true, .. })));
    assert_eq!(host.upload_count(), 0);

    // 2. Metadata + first frame arrive -> Ready, first frame uploaded once, paused -> inactive!
    host.load_metadata(10.0, (1280, 720));
    host.load_first_frame();
    let active = run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(50), true);
    assert!(!active, "paused ready clip with landed first frame must be idle");
    assert_eq!(c.state(), PlayerState::Ready);
    assert_eq!(c.duration, Some(10.0));
    assert_eq!(c.size, Some((1280, 720)));
    assert_eq!(c.presented, Some(0.0));
    assert_eq!(host.upload_count(), 1);
    assert_eq!(next_due(&c, true, t0), None, "paused clip sleeps with no deadline");

    // 3. Subsequent pulls while paused perform ZERO uploads.
    assert!(!run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(100), true));
    assert_eq!(host.upload_count(), 1);

    // 4. Play at 1.5x with volume 0.5 unmuted -> reconciles commands and arms rVFC.
    c.muted = false;
    c.volume = 0.5;
    step(&mut c, Event::Rate(1.5));
    step(&mut c, Event::Play);
    host.commands.clear();
    let active = run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(120), true);
    assert!(active);
    assert_eq!(c.state(), PlayerState::Playing);
    assert!(host.commands.contains(&Command::SetMuted(false)));
    assert!(host.commands.contains(&Command::SetVolume(0.5)));
    assert!(host.commands.contains(&Command::SetRate(1.5)));
    assert!(host.commands.contains(&Command::ArmRvfc));
    assert_eq!(host.upload_count(), 0, "no new rVFC frame yet, so zero GPU upload");
    assert!(next_due(&c, true, t0).is_some(), "rVFC-backed playing clip uses heartbeat deadline");

    // 5. rVFC delivers a new frame -> uploads once, updates presented_time and time.
    host.emit_rvfc(1.25);
    host.commands.clear();
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(150), true));
    assert_eq!(host.upload_count(), 1);
    assert_eq!(c.presented, Some(1.25));
    assert_eq!(c.time, 1.25);

    // 6. Pause -> SetRate(0.0), idle, zero uploads.
    step(&mut c, Event::Pause);
    host.commands.clear();
    assert!(!run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(200), true));
    assert_eq!(c.state(), PlayerState::Ready);
    assert!(host.commands.contains(&Command::SetRate(0.0)));
    assert_eq!(host.upload_count(), 0);

    // 7. Seek while paused -> Seeking until seeked frame lands.
    step(&mut c, Event::Seek { to: 6.0, exact: false });
    host.commands.clear();
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(220), true));
    assert!(c.is_seeking());
    assert!(host.commands.contains(&Command::Seek { at: 6.0, exact: false }));
    host.emit_seeked(6.0);
    assert!(!run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(260), true));
    assert!(!c.is_seeking());
    assert_eq!(c.presented, Some(6.0));
    assert_eq!(host.upload_count(), 1);

    // 8. Looping end restarts cleanly from 0; non-looping end reaches Ended.
    c.looping = true;
    step(&mut c, Event::Play);
    let _ = run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(300), true);
    host.current_time = 10.0;
    host.ended = true;
    host.commands.clear();
    let gen_before = c.generation;
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(350), true));
    assert!(host.commands.contains(&Command::Restart(1.5)));
    assert_eq!(c.state(), PlayerState::Playing);
    assert!(c.generation > gen_before);

    // Now finish without looping.
    c.looping = false;
    host.emit_rvfc(0.1);
    let _ = run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(400), true);
    host.current_time = 10.0;
    host.ended = true;
    assert!(!run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(450), true));
    assert_eq!(c.state(), PlayerState::Ended);
}

#[test]
fn audio_lifecycle_primes_play_while_loading_and_handles_errors() {
    let source = MediaSource::File(PathBuf::from("sounds/tap.m4a"));
    let mut c = Control { kind: Kind::Audio, muted: false, ..Control::default() };
    let mut host = FakeMediaHost::new(Kind::Audio, false);
    let t0 = rune_core::time::now();

    // User presses play inside a click handler before metadata loads -> primes play() immediately.
    step(&mut c, Event::Play);
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0, false));
    assert!(host.commands.contains(&Command::PrimePlay(1.0)));
    assert_eq!(host.upload_count(), 0);

    // Metadata arrives -> Ready + Playing, zero frame uploads.
    host.load_metadata(2.0, (0, 0));
    host.commands.clear();
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(30), false));
    assert_eq!(c.state(), PlayerState::Playing);
    assert_eq!(c.duration, Some(2.0));
    assert_eq!(c.size, None);
    assert_eq!(host.upload_count(), 0);

    // A browser seek can land at a keyframe far from the original target.
    step(&mut c, Event::Seek { to: 1.8, exact: false });
    run_web_turn(&mut c, &source, &[], &mut host, t0, false);
    assert!(c.is_seeking());
    host.emit_seeked(1.0);
    run_web_turn(&mut c, &source, &[], &mut host, t0, false);
    assert!(!c.is_seeking());
    assert_eq!(c.time, 1.0);

    // Updating the metadata after opening keeps the reported duration current.
    host.duration = 2.5;
    run_web_turn(&mut c, &source, &[], &mut host, t0, false);
    assert_eq!(c.duration, Some(2.5));

    // MediaError drops the element and fails the clip cleanly.
    host.error = Some((4, "MEDIA_ERR_SRC_NOT_SUPPORTED".into()));
    host.commands.clear();
    assert!(!run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(60), false));
    assert!(matches!(c.state(), PlayerState::Failed(ref s) if s.contains("CORS")));
    assert!(!host.has_element());
    assert!(host.commands.contains(&Command::Drop));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video"))))]
#[test]
fn js_element_access_classification_and_lazy_creation() {
    assert_eq!(classify_element_access(false, false, false), ElementAccess::Unavailable);
    assert_eq!(classify_element_access(false, false, true), ElementAccess::Unavailable);
    assert_eq!(classify_element_access(true, true, false), ElementAccess::Unavailable);
    assert_eq!(classify_element_access(true, true, true), ElementAccess::Unavailable);
    assert_eq!(classify_element_access(true, false, false), ElementAccess::Create);
    assert_eq!(classify_element_access(true, false, true), ElementAccess::Ready);

    // Lazy creation for a paused video clip (before preload/play/first draw) creates the
    // detached element on demand for a valid URL (including MediaSource blob: URLs).
    let t0 = rune_core::time::now();
    let mut c = Control { muted: true, kind: Kind::Video, ..Control::default() };
    let source = MediaSource::Url("blob:https://example.com/1234-5678".into());
    let mut host = FakeMediaHost::new(Kind::Video, true);
    assert!(!host.has_element());
    assert_eq!(classify_element_access(true, c.failed(), host.has_element()), ElementAccess::Create);
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0, false));
    assert!(host.has_element());
    assert!(!c.failed());
    assert_eq!(classify_element_access(true, c.failed(), host.has_element()), ElementAccess::Ready);

    // Invalid source fails the clip and leaves no element to expose.
    let mut bad = Control { muted: true, kind: Kind::Video, ..Control::default() };
    let bad_source = MediaSource::Url("file:///tmp/movie.mp4".into());
    let mut bad_host = FakeMediaHost::new(Kind::Video, true);
    assert!(!run_web_turn(&mut bad, &bad_source, &[], &mut bad_host, t0, false));
    assert!(!bad_host.has_element());
    assert!(bad.failed());
    assert_eq!(classify_element_access(true, bad.failed(), bad_host.has_element()), ElementAccess::Unavailable);
}
#[test]
fn validate_track_url_accepts_web_urls_and_rejects_local_paths() {
    assert_eq!(validate_track_url("  https://cdn.example.com/en.vtt \n").unwrap(), "https://cdn.example.com/en.vtt");
    assert_eq!(validate_track_url("http://localhost:8080/subs.vtt").unwrap(), "http://localhost:8080/subs.vtt");
    assert_eq!(validate_track_url("blob:https://example.com/abcd-1234").unwrap(), "blob:https://example.com/abcd-1234");
    assert_eq!(validate_track_url("data:text/vtt;base64,V0VCVlRU").unwrap(), "data:text/vtt;base64,V0VCVlRU");
    assert_eq!(validate_track_url("subs/en.vtt").unwrap(), "subs/en.vtt");
    assert_eq!(validate_track_url("/api/subtitles/42.vtt").unwrap(), "/api/subtitles/42.vtt");

    assert!(validate_track_url("").is_err());
    assert!(validate_track_url("   \t ").is_err());
    assert!(validate_track_url("file:///tmp/en.vtt").is_err());
    assert!(validate_track_url("FILE:///tmp/en.vtt").is_err());
    assert!(validate_track_url(r"C:\subs\en.vtt").is_err());
    assert!(validate_track_url(r"subs\en.vtt").is_err());
}

#[test]
fn text_track_registry_add_select_replace_remove_and_clear() {
    let mut reg = TextTrackRegistry::default();
    assert!(reg.is_empty());
    assert_eq!(reg.active(), None);
    assert!(reg.active_cues().is_empty());

    // Invalid URLs fail cleanly without mutating state.
    assert_eq!(reg.add("   ", "en", Some("English")), None);
    assert_eq!(reg.add("file:///subs.vtt", "en", None), None);
    assert!(reg.is_empty());

    // First track added to an empty registry auto-selects in `hidden` mode.
    let (en, dirty) = reg.add(" https://example.com/en.vtt ", " en ", Some(" English ")).unwrap();
    assert!(dirty);
    assert_eq!(en, 1);
    assert_eq!(reg.active(), Some(en));
    assert_eq!(reg.mode_for(en, false, false), TrackMode::Hidden);
    assert_eq!(reg.tracks()[0].url, "https://example.com/en.vtt");
    assert_eq!(reg.tracks()[0].language, "en");
    assert_eq!(reg.tracks()[0].label.as_deref(), Some("English"));
    let en_rev1 = reg.tracks()[0].revision;
    assert!(reg.has_revision(en, en_rev1));

    // Additional tracks preserve the current active track.
    let (fr, dirty) = reg.add("https://example.com/fr.vtt", "fr", Some("  ")).unwrap();
    assert!(!dirty);
    assert_eq!(fr, 2);
    assert_eq!(reg.active(), Some(en));
    assert_eq!(reg.mode_for(fr, false, false), TrackMode::Disabled);
    assert_eq!(reg.tracks()[1].label, None);

    // Selecting unknown track fails; selecting already-active track is a no-op.
    assert_eq!(reg.select(Some(999)), None);
    assert_eq!(reg.select(Some(en)), Some(false));

    // Active cues normalize & deduplicate; switching tracks clears stale cues.
    assert!(reg.set_active_cues(vec![String::new(), "Hello\nworld".into(), "Second speaker".into()]));
    assert!(!reg.set_active_cues(vec!["Hello\nworld".into(), "Second speaker".into()]));
    assert_eq!(reg.active_cues(), &["Hello\nworld", "Second speaker"]);
    assert_eq!(join_active_cues(reg.active_cues()).as_deref(), Some("Hello\nworld\nSecond speaker"));
    assert_eq!(join_active_cues(&[]), None);

    assert_eq!(reg.select(Some(fr)), Some(true));
    assert_eq!(reg.active(), Some(fr));
    assert_eq!(reg.mode_for(en, false, false), TrackMode::Disabled);
    assert_eq!(reg.mode_for(fr, false, false), TrackMode::Hidden);
    assert!(reg.active_cues().is_empty());

    // Explicit `None` disable stays disabled when another track is appended.
    assert_eq!(reg.select(None), Some(true));
    assert_eq!(reg.select(None), Some(false));
    let (es, dirty) = reg.add("https://example.com/es.vtt", "es", Some("Español")).unwrap();
    assert!(!dirty);
    assert_eq!(reg.active(), None);
    assert_eq!(reg.mode_for(es, false, false), TrackMode::Disabled);

    // Replace with identical spec is idempotent (no DOM reload, revision unchanged).
    assert_eq!(
        reg.replace(en, "https://example.com/en.vtt", "en", Some("English")),
        Some(TrackReplaceOutcome { dom_dirty: false, view_dirty: false }),
    );
    assert!(reg.has_revision(en, en_rev1));

    // Replace inactive track updates revision & marks DOM dirty without triggering view rebuild.
    assert_eq!(
        reg.replace(en, "https://example.com/en-v2.vtt", "en-US", Some("English (CC)")),
        Some(TrackReplaceOutcome { dom_dirty: true, view_dirty: false }),
    );
    assert!(!reg.has_revision(en, en_rev1));

    // Replace active track with displayed cues clears stale cues and marks view dirty.
    assert_eq!(reg.select(Some(en)), Some(true));
    assert!(reg.set_active_cues(vec!["Old line".into()]));
    assert_eq!(
        reg.replace(en, "https://example.com/en-v3.vtt", "en-US", Some("English (CC)")),
        Some(TrackReplaceOutcome { dom_dirty: true, view_dirty: true }),
    );
    assert_eq!(reg.active(), Some(en));
    assert!(reg.active_cues().is_empty());

    // Invalid replace URL or unknown ID returns None without losing active track.
    assert_eq!(reg.replace(en, "file:///bad.vtt", "en", None), None);
    assert_eq!(reg.replace(404, "https://example.com/x.vtt", "en", None), None);
    assert_eq!(reg.active(), Some(en));

    // Removing inactive track keeps active selection; removing active track clears selection & cues.
    assert_eq!(reg.remove(404), None);
    assert_eq!(reg.remove(fr), Some(false));
    assert_eq!(reg.active(), Some(en));
    assert!(reg.set_active_cues(vec!["Line".into()]));
    assert_eq!(reg.remove(en), Some(true));
    assert_eq!(reg.active(), None);
    assert!(reg.active_cues().is_empty());

    // Clear removes remaining tracks; clearing an already-empty registry is a no-op.
    assert_eq!(reg.clear(), (true, false));
    assert_eq!(reg.clear(), (false, false));

    // Adding after emptying auto-selects again (single-track remove-then-add workflow).
    let (de, dirty) = reg.add("https://example.com/de.vtt", "de", Some("Deutsch")).unwrap();
    assert!(dirty);
    assert_eq!(reg.active(), Some(de));
    assert!(de > es);
    assert!(reg.set_active_cues(vec!["Hallo".into()]));
    assert_eq!(reg.clear(), (true, true));
    assert!(!reg.clear_active_cues());
}

#[test]
fn pip_access_classification_and_event_state_transitions() {
    // Audio clips never allow PiP.
    assert_eq!(classify_pip_access(Kind::Audio, true, false, false), ElementAccess::Unavailable);
    assert_eq!(classify_pip_access(Kind::Audio, true, false, true), ElementAccess::Unavailable);
    // Headless or failed video clips cannot enter PiP.
    assert_eq!(classify_pip_access(Kind::Video, false, false, true), ElementAccess::Unavailable);
    assert_eq!(classify_pip_access(Kind::Video, true, true, true), ElementAccess::Unavailable);
    // Active non-failed video clips lazily create or reuse the element.
    assert_eq!(classify_pip_access(Kind::Video, true, false, false), ElementAccess::Create);
    assert_eq!(classify_pip_access(Kind::Video, true, false, true), ElementAccess::Ready);

    assert!(can_enter_pip(Kind::Video, true, false, true, false, true));
    assert!(!can_enter_pip(Kind::Audio, true, false, true, false, true));
    assert!(!can_enter_pip(Kind::Video, false, false, true, false, true));
    assert!(!can_enter_pip(Kind::Video, true, true, true, false, true));
    assert!(!can_enter_pip(Kind::Video, true, false, false, false, true));
    assert!(!can_enter_pip(Kind::Video, true, false, true, true, true));
    assert!(!can_enter_pip(Kind::Video, true, false, true, false, false));

    // Event-driven PiP state transitions deduplicate repeated events.
    let mut pip = false;
    assert!(!apply_pip_state(&mut pip, false));
    assert!(apply_pip_state(&mut pip, true));
    assert!(pip);
    assert!(!apply_pip_state(&mut pip, true));
    assert!(apply_pip_state(&mut pip, false));
    assert!(!pip);
}

#[test]
fn desired_track_mode_truth_table_and_strings() {
    let cases = [
        (false, false, false, TrackMode::Disabled),
        (false, false, true, TrackMode::Disabled),
        (false, true, false, TrackMode::Disabled),
        (false, true, true, TrackMode::Disabled),
        (true, false, false, TrackMode::Hidden),
        (true, false, true, TrackMode::Hidden),
        (true, true, false, TrackMode::Hidden),
        (true, true, true, TrackMode::Showing),
    ];
    for (is_active, in_pip, pip_native_captions, expected) in cases {
        assert_eq!(
            desired_track_mode(is_active, in_pip, pip_native_captions),
            expected,
            "is_active={is_active} in_pip={in_pip} pip_native_captions={pip_native_captions}",
        );
    }
    assert_eq!(TrackMode::Disabled.as_str(), "disabled");
    assert_eq!(TrackMode::Hidden.as_str(), "hidden");
    assert_eq!(TrackMode::Showing.as_str(), "showing");
}

#[test]
fn pip_native_captions_mode_transitions() {
    let mut reg = TextTrackRegistry::default();
    let (en, _) = reg.add("https://example.com/en.vtt", "en", Some("English")).unwrap();
    let (fr, _) = reg.add("https://example.com/fr.vtt", "fr", Some("French")).unwrap();
    let mut in_pip = false;
    let mut pip_native_captions = false;

    // Default (opt-in false): entering and leaving PiP keeps active track Hidden.
    assert!(apply_pip_state(&mut in_pip, true));
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Hidden);
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Disabled);
    assert!(apply_pip_state(&mut in_pip, false));
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Hidden);

    // Enabling pip_native_captions outside PiP keeps active track Hidden (no canvas double-render).
    pip_native_captions = true;
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Hidden);
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Disabled);

    // enterpictureinpicture -> active switches Hidden -> Showing; inactive remains Disabled.
    assert!(apply_pip_state(&mut in_pip, true));
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Showing);
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Disabled);

    // leavepictureinpicture -> active restores Showing -> Hidden.
    assert!(apply_pip_state(&mut in_pip, false));
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Hidden);
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Disabled);

    // Toggling pip_native_captions while already in PiP switches Hidden <-> Showing immediately.
    assert!(apply_pip_state(&mut in_pip, true));
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Showing);
    pip_native_captions = false;
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Hidden);
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Disabled);
    pip_native_captions = true;
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Showing);

    // select_text_track while in PiP swaps Showing to the new active track and disables the old.
    assert_eq!(reg.select(Some(fr)), Some(true));
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Disabled);
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Showing);

    // replace_text_track while in PiP keeps replaced active track Showing and inactive Disabled.
    let fr_outcome = reg.replace(fr, "https://example.com/fr-v2.vtt", "fr", Some("Français")).unwrap();
    assert!(fr_outcome.dom_dirty);
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Showing);
    let en_outcome = reg.replace(en, "https://example.com/en-v2.vtt", "en", Some("English")).unwrap();
    assert!(en_outcome.dom_dirty);
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Disabled);

    // select(None) while in PiP disables all tracks; re-entering PiP with None stays Disabled.
    assert_eq!(reg.select(None), Some(true));
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Disabled);
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Disabled);
    assert!(apply_pip_state(&mut in_pip, false));
    assert!(apply_pip_state(&mut in_pip, true));
    assert_eq!(reg.mode_for(en, in_pip, pip_native_captions), TrackMode::Disabled);
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Disabled);

    // remove_text_track while in PiP: removing inactive keeps active Showing; removing active disables all.
    assert_eq!(reg.select(Some(fr)), Some(true));
    assert_eq!(reg.remove(en), Some(false));
    assert_eq!(reg.mode_for(fr, in_pip, pip_native_captions), TrackMode::Showing);
    assert_eq!(reg.remove(fr), Some(true));
    assert_eq!(reg.active(), None);

    // add_text_track while in PiP: first track into empty registry auto-selects as Showing;
    // second track stays Disabled while the first remains Showing.
    let (es, dirty) = reg.add("https://example.com/es.vtt", "es", Some("Español")).unwrap();
    assert!(dirty);
    assert_eq!(reg.mode_for(es, in_pip, pip_native_captions), TrackMode::Showing);
    let (de, dirty) = reg.add("https://example.com/de.vtt", "de", Some("Deutsch")).unwrap();
    assert!(!dirty);
    assert_eq!(reg.mode_for(es, in_pip, pip_native_captions), TrackMode::Showing);
    assert_eq!(reg.mode_for(de, in_pip, pip_native_captions), TrackMode::Disabled);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
#[test]
fn non_web_player_text_tracks_and_pip_are_clean_no_ops() {
    let player = crate::video::Player::url("https://example.com/movie.mp4");
    assert_eq!(player.add_text_track("https://example.com/en.vtt", "en", Some("English")), None);
    assert!(!player.replace_text_track(1, "https://example.com/fr.vtt", "fr", None));
    assert!(!player.remove_text_track(1));
    player.clear_text_tracks();
    assert!(!player.select_text_track(Some(1)));
    assert_eq!(player.select_text_track(None), !cfg!(all(target_arch = "wasm32", target_os = "unknown")));
    assert_eq!(player.active_text_track(), None);
    assert!(player.active_text_cues().is_empty());
    assert_eq!(player.active_text_cue(), None);
    assert!(!player.can_enter_picture_in_picture());
    player.request_picture_in_picture();
    player.exit_picture_in_picture();
    assert!(!player.is_picture_in_picture());
    assert!(!player.pip_native_captions());
    player.set_pip_native_captions(true);
    assert!(!player.pip_native_captions());
    assert!(!player.autoplay_blocked());
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video"))))]
#[test]
fn video_played_before_surface_loads_and_attaches_cleanly() {
    let source = MediaSource::Url("https://cdn.example.com/deferred.mp4".into());
    let mut c = Control { muted: true, kind: Kind::Video, ..Control::default() };
    let mut host = FakeMediaHost::new(Kind::Video, true);
    let t0 = rune_core::time::now();

    // App calls play() while still rendering a loading spinner (no El::video surface yet).
    step(&mut c, Event::Play);
    assert_eq!(c.state(), PlayerState::Loading);
    assert!(c.playing());

    // First pre-surface drive (`push_video = false`) creates the detached <video>,
    // sets src, and primes play() synchronously.
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0, false));
    assert!(host.has_element());
    assert!(host.commands.contains(&Command::Create {
        url: "https://cdn.example.com/deferred.mp4".into(),
        kind: Kind::Video,
        muted: true,
        volume: 1.0,
    }));
    assert!(host.commands.contains(&Command::PrimePlay(1.0)));
    assert_eq!(host.upload_count(), 0);
    assert_eq!(c.state(), PlayerState::Loading);

    // Browser delivers loadedmetadata + loadeddata while no surface exists yet -> clip leaves
    // PlayerState::Loading and reports dimensions so the view can mount El::video.
    host.load_metadata(12.0, (1920, 1080));
    host.load_first_frame();
    host.commands.clear();
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(40), false));
    assert_eq!(c.state(), PlayerState::Playing);
    assert_eq!(c.duration, Some(12.0));
    assert_eq!(c.size, Some((1920, 1080)));
    assert!(host.commands.contains(&Command::SetRate(1.0)));
    assert!(!host.commands.iter().any(|cmd| matches!(cmd, Command::Create { .. })));
    assert_eq!(host.upload_count(), 0);

    // View now renders El::video -> first pull (`push_video = true`) reuses the live element,
    // uploads the decoded frame, and arms rVFC without recreating <video>.
    host.commands.clear();
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(60), true));
    assert!(!host.commands.iter().any(|cmd| matches!(cmd, Command::Create { .. })));
    assert_eq!(host.upload_count(), 1);
    assert!(host.commands.contains(&Command::ArmRvfc));
    assert_eq!(c.presented, Some(0.0));
    assert_eq!(c.state(), PlayerState::Playing);

    // Subsequent rVFC frame advances presentation cleanly.
    host.emit_rvfc(0.5);
    host.commands.clear();
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(100), true));
    assert_eq!(host.upload_count(), 1);
    assert_eq!(c.presented, Some(0.5));
    assert_eq!(c.time, 0.5);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video"))))]
#[test]
fn video_paused_before_metadata_transitions_to_ready_and_attaches_idle() {
    let source = MediaSource::Url("https://cdn.example.com/paused-deferred.mp4".into());
    let mut c = Control { muted: true, kind: Kind::Video, ..Control::default() };
    let mut host = FakeMediaHost::new(Kind::Video, true);
    let t0 = rune_core::time::now();

    step(&mut c, Event::Play);
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0, false));
    assert!(host.commands.contains(&Command::PrimePlay(1.0)));

    // Pausing while still loading cancels primed play without dropping the element.
    step(&mut c, Event::Pause);
    host.commands.clear();
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(20), false));
    assert!(host.commands.contains(&Command::CancelPrimePlay));
    assert_eq!(c.state(), PlayerState::Loading);

    // Metadata + first frame arrive before surface -> transitions to Ready.
    host.load_metadata(8.0, (1280, 720));
    host.load_first_frame();
    host.commands.clear();
    assert!(!run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(40), false));
    assert_eq!(c.state(), PlayerState::Ready);
    assert_eq!(c.size, Some((1280, 720)));
    assert_eq!(host.upload_count(), 0);

    // Mounting El::video later uploads the first frame once and stays idle.
    host.commands.clear();
    assert!(!run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(60), true));
    assert_eq!(host.upload_count(), 1);
    assert_eq!(c.presented, Some(0.0));
    assert_eq!(c.state(), PlayerState::Ready);
}

#[test]
fn autoplay_blocked_before_metadata_stays_loading_then_lands_in_ready() {
    let source = MediaSource::Url("https://cdn.example.com/song.mp3".into());
    let mut c = Control { kind: Kind::Audio, muted: false, ..Control::default() };
    let mut host = FakeMediaHost::new(Kind::Audio, false);
    let t0 = rune_core::time::now();
    step(&mut c, Event::Play);
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0, false));
    assert!(host.commands.contains(&Command::PrimePlay(1.0)));
    let g = c.generation;
    assert!(apply_play_error(&mut c, PlayErrorAction::Pause));
    assert_eq!((c.state(), c.playing(), c.autoplay_blocked, c.generation), (PlayerState::Loading, false, true, g + 1));
    host.commands.clear();
    assert!(run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(20), false));
    assert!(host.commands.contains(&Command::CancelPrimePlay) && !host.commands.iter().any(|k| matches!(k, Command::PrimePlay(_))));
    assert_eq!((c.state(), c.autoplay_blocked), (PlayerState::Loading, true));
    host.load_metadata(10.0, (0, 0));
    host.commands.clear();
    assert!(!run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(40), false));
    assert_eq!((c.state(), c.playing(), c.autoplay_blocked, c.duration), (PlayerState::Ready, false, true, Some(10.0)));
    assert!(!host.commands.iter().any(|k| matches!(k, Command::PrimePlay(_)) || matches!(k, Command::SetRate(r) if *r > 0.0)));
    step(&mut c, Event::Play);
    host.commands.clear();
    assert!(!c.autoplay_blocked && run_web_turn(&mut c, &source, &[], &mut host, t0 + Duration::from_millis(60), false));
    assert_eq!(c.state(), PlayerState::Playing);
    assert!(host.commands.contains(&Command::SetRate(1.0)));
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
#[test]
fn web_audio_only_rejects_video_source_and_playback() {
    let vid = MediaSource::Url("https://cdn.example.com/clip.mp4".into());
    assert!(validate_source(&vid, &[], Kind::Video).unwrap_err().contains("web-video"));
    assert!(validate_source(&MediaSource::File(PathBuf::from("sounds/tap.m4a")), &[], Kind::Audio).is_ok());
    let mut c = Control { kind: Kind::Video, ..Control::default() };
    let mut host = FakeMediaHost::new(Kind::Video, false);
    assert!(!run_web_turn(&mut c, &vid, &[], &mut host, rune_core::time::now(), false));
    assert!(matches!(c.state(), PlayerState::Failed(ref s) if s.contains("web-video")));
    assert!(!host.has_element());
}
