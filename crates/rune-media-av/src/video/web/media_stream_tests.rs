use super::state::*;
use crate::video::phases::{Event, Item, step};
use crate::video::{Control, Kind, MediaSource, Meta, PlayerState};
use std::time::Duration;

#[derive(Default)]
struct LiveFakeHost {
    exists: bool,
    ready_state: u16,
    duration: f64,
    size: (u32, u32),
    current_time: f64,
    ended: bool,
    stream_snapshot: Option<StreamTrackSnapshot>,
    seeking: bool,
    rvfc_token: u64,
    rvfc_media_time: Option<f64>,
    event_token: u64,
    tracker: FrameUploadTracker,
    create_calls: Vec<String>,
    drop_calls: usize,
    stop_live_ended_calls: usize,
    liveness_poll: bool,
    seek_calls: usize,
    restart_calls: usize,
    arm_calls: usize,
    uploads: Vec<(u64, f64)>,
}

impl LiveFakeHost {
    fn new(rvfc_supported: bool) -> Self {
        Self {
            duration: f64::NAN,
            tracker: FrameUploadTracker::new(rvfc_supported),
            ..Self::default()
        }
    }

    fn emit_rvfc(&mut self, t: f64) {
        self.ready_state = HAVE_CURRENT_DATA;
        self.current_time = t;
        self.rvfc_token += 1;
        self.rvfc_media_time = Some(t);
    }
}

impl WebMediaHost for LiveFakeHost {
    fn has_element(&self) -> bool {
        self.exists
    }

    fn create_element(
        &mut self,
        url: &str,
        _kind: Kind,
        _muted: bool,
        _volume: f32,
    ) -> Result<(), String> {
        self.exists = true;
        self.create_calls.push(url.to_owned());
        Ok(())
    }

    fn drop_element(&mut self) {
        self.exists = false;
        self.liveness_poll = false;
        self.drop_calls += 1;
    }

    fn stop_live_ended(&mut self) {
        self.liveness_poll = false;
        self.stop_live_ended_calls += 1;
    }

    fn set_live_liveness_poll(&mut self, enabled: bool) {
        self.liveness_poll = enabled;
    }

    fn item(&mut self, kind: Kind) -> Item {
        item_from_dom(
            None,
            self.ready_state,
            effective_duration(self.duration, true),
            self.size.0,
            self.size.1,
            kind,
        )
    }

    fn meta(&self, kind: Kind) -> Option<Meta> {
        parse_metadata(
            effective_duration(self.duration, true),
            self.size.0,
            self.size.1,
            kind,
        )
    }

    fn set_muted(&mut self, _muted: bool) {}
    fn set_volume(&mut self, _volume: f32) {}

    fn seek_to(&mut self, _at: f64, _exact: bool) {
        self.seek_calls += 1;
    }

    fn set_rate(&mut self, _rate: f32) {}

    fn restart(&mut self, _rate: f32) {
        self.restart_calls += 1;
    }

    fn prime_play(&mut self, _rate: f32) {}
    fn cancel_prime_play(&mut self) {}

    fn current_time(&self) -> f64 {
        self.current_time
    }

    fn seeking(&self) -> bool {
        self.seeking
    }

    fn ended(&self) -> bool {
        self.ended
            || self
                .stream_snapshot
                .is_some_and(|snapshot| evaluate_stream_ended(snapshot, false, false))
    }

    fn arm_video_frame(&mut self) {
        self.arm_calls += 1;
    }

    fn maybe_push_frame(
        &mut self,
        next_id: &mut dyn FnMut() -> u64,
    ) -> Result<Option<f64>, String> {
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
        let id = next_id();
        self.tracker
            .mark_uploaded(self.rvfc_token, self.event_token, pts);
        self.uploads.push((id, pts));
        Ok(Some(pts))
    }
}

fn live_control() -> Control {
    Control {
        kind: Kind::Video,
        muted: true,
        live_stream: true,
        ..Control::default()
    }
}

fn live_source() -> MediaSource {
    MediaSource::Url("mediastream:".into())
}

#[test]
fn validate_media_stream_probe_rejects_non_streams_and_accepts_valid() {
    assert!(
        validate_media_stream_probe(StreamProbe {
            is_object: false,
            is_instance: None,
            has_get_video_tracks: false,
            has_active_bool: false,
        })
        .is_err()
    );
    assert!(
        validate_media_stream_probe(StreamProbe {
            is_object: true,
            is_instance: Some(false),
            has_get_video_tracks: true,
            has_active_bool: true,
        })
        .is_err()
    );
    assert!(
        validate_media_stream_probe(StreamProbe {
            is_object: true,
            is_instance: Some(true),
            has_get_video_tracks: false,
            has_active_bool: true,
        })
        .is_err()
    );
    assert!(
        validate_media_stream_probe(StreamProbe {
            is_object: true,
            is_instance: Some(true),
            has_get_video_tracks: true,
            has_active_bool: false,
        })
        .is_err()
    );
    assert!(
        validate_media_stream_probe(StreamProbe {
            is_object: true,
            is_instance: Some(true),
            has_get_video_tracks: true,
            has_active_bool: true,
        })
        .is_ok()
    );
    assert!(
        validate_media_stream_probe(StreamProbe {
            is_object: true,
            is_instance: None,
            has_get_video_tracks: true,
            has_active_bool: true,
        })
        .is_ok()
    );
}

#[test]
fn validate_initial_stream_tracks_rejects_audio_only_empty_and_ended_streams() {
    let snap = |active, video_total, video_live| StreamTrackSnapshot {
        active,
        video_total,
        video_live,
    };
    // Active audio-only stream (0 video tracks) must fail immediately instead of timing out.
    let err = validate_initial_stream_tracks(snap(Some(true), 0, 0)).unwrap_err();
    assert!(err.contains("no video tracks"));
    // Empty `new MediaStream()` also fails immediately.
    assert!(validate_initial_stream_tracks(snap(Some(false), 0, 0)).is_err());
    // Streams whose video tracks are already ended fail (with or without remaining live audio).
    let err = validate_initial_stream_tracks(snap(Some(true), 1, 0)).unwrap_err();
    assert!(err.contains("ended"));
    assert!(validate_initial_stream_tracks(snap(Some(false), 1, 0)).is_err());
    // Streams with at least one live video track (including muted tracks, still `"live"`) pass.
    assert!(validate_initial_stream_tracks(snap(Some(true), 1, 1)).is_ok());
    assert!(validate_initial_stream_tracks(snap(Some(true), 2, 1)).is_ok());
}

#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "web-video")
)))]
#[test]
fn rejected_audio_only_stream_fails_immediately_without_creating_element() {
    let t0 = rune_core::time::now();
    let src = live_source();
    let mut c = live_control();
    let err = validate_initial_stream_tracks(StreamTrackSnapshot {
        active: Some(true),
        video_total: 0,
        video_live: 0,
    })
    .unwrap_err();
    c.fail(err.to_owned());

    let mut host = LiveFakeHost::new(true);
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Failed(err.to_owned()));
    assert!(host.create_calls.is_empty());
    assert!(!host.liveness_poll);
    assert_eq!(next_due(&c, true, t0), None);
}

#[test]
fn evaluate_stream_ended_tracks_video_and_stream_liveness() {
    let snap = |active, video_total, video_live| StreamTrackSnapshot {
        active,
        video_total,
        video_live,
    };
    // Active video track (including transient WebRTC mute, where readyState stays "live").
    assert!(!evaluate_stream_ended(snap(Some(true), 1, 1), false, false));
    // One of two video tracks ended: still live.
    assert!(!evaluate_stream_ended(snap(Some(true), 2, 1), false, false));
    // All video tracks ended even though an audio track keeps `stream.active == true`.
    assert!(evaluate_stream_ended(snap(Some(true), 1, 0), false, false));
    // Last video track removed via `removeTrack` while audio remains (even before element attach).
    assert!(evaluate_stream_ended(snap(Some(true), 0, 0), false, false));
    // Empty or inactive stream is treated as ended.
    assert!(evaluate_stream_ended(snap(Some(false), 0, 0), false, false));
    assert!(evaluate_stream_ended(snap(Some(false), 1, 1), false, false));
    // Browser `ended` or `inactive` event ends the stream immediately.
    assert!(evaluate_stream_ended(snap(Some(true), 1, 1), true, false));
    assert!(evaluate_stream_ended(snap(Some(true), 1, 1), false, true));
}

#[test]
fn effective_duration_and_cross_origin_for_live_stream() {
    assert_eq!(element_cross_origin_for_source(Kind::Video, true), None);
    assert_eq!(element_cross_origin_for_source(Kind::Audio, true), None);
    assert_eq!(
        element_cross_origin_for_source(Kind::Video, false),
        Some("anonymous")
    );
    assert_eq!(element_cross_origin_for_source(Kind::Audio, false), None);

    assert_eq!(effective_duration(f64::NAN, true), f64::INFINITY);
    assert_eq!(effective_duration(f64::INFINITY, true), f64::INFINITY);
    assert_eq!(effective_duration(12.0, true), f64::INFINITY);
    assert!(effective_duration(f64::NAN, false).is_nan());
    assert_eq!(effective_duration(12.0, false), 12.0);
}

#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "web-video")
)))]
#[test]
fn live_stream_lifecycle_nan_duration_no_op_controls_and_non_restartable_end() {
    let t0 = rune_core::time::now();
    let src = live_source();
    let mut c = live_control();
    let mut host = LiveFakeHost::new(true);

    // Initial turn creates element with empty URL (bound via `srcObject`, not `src`).
    step(&mut c, Event::Play);
    assert!(run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(host.create_calls, vec![String::new()]);
    assert_eq!(c.state(), PlayerState::Loading);

    // Metadata arrives with `duration == NaN` (seen on some live streams) and non-zero size.
    host.ready_state = HAVE_METADATA;
    host.duration = f64::NAN;
    host.size = (1280, 720);
    assert!(run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Playing);
    assert_eq!(c.duration, None);
    assert_eq!(c.size, Some((1280, 720)));

    // First rVFC frame uploads once and updates time; unchanged pull uploads nothing.
    host.emit_rvfc(1.25);
    assert!(run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(host.uploads, vec![(1, 1.25)]);
    assert_eq!(c.time, 1.25);
    assert!(run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(host.uploads.len(), 1);

    // Seek, step (including step(0)), and looping are strict no-ops on live streams.
    c.autoplay_blocked = true;
    c.looping = true;
    let gen_before = c.generation;
    step(
        &mut c,
        Event::Seek {
            to: 99.0,
            exact: true,
        },
    );
    step(
        &mut c,
        Event::Seek {
            to: 0.0,
            exact: false,
        },
    );
    step(&mut c, Event::Step(1));
    step(&mut c, Event::Step(0));
    assert_eq!(c.time, 1.25);
    assert!(c.playing());
    assert!(c.autoplay_blocked);
    assert_eq!(c.generation, gen_before);
    assert!(!c.is_seeking());
    assert!(run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(host.seek_calls, 0);

    assert!(host.arm_calls >= 1);
    let arms_before_end = host.arm_calls;
    // Track ends: moves to Ended (even with `looping == true`), skips new uploads, stops once.
    host.ended = true;
    host.emit_rvfc(2.0);
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Ended);
    assert_eq!(host.uploads.len(), 1);
    assert_eq!(host.restart_calls, 0);
    assert_eq!(host.stop_live_ended_calls, 1);
    assert_eq!(host.arm_calls, arms_before_end);
    assert!(
        host.exists,
        "ready element stays alive to hold the last frame until drop"
    );
    assert_eq!(next_due(&c, true, t0), None);

    // Ended live stream is non-restartable on play/seek/step and stop_live_ended is idempotent.
    let ended_gen = c.generation;
    step(&mut c, Event::Play);
    step(
        &mut c,
        Event::Seek {
            to: 0.0,
            exact: true,
        },
    );
    step(&mut c, Event::Step(-1));
    assert_eq!(c.state(), PlayerState::Ended);
    assert_eq!(c.generation, ended_gen);
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(host.stop_live_ended_calls, 1);
    assert_eq!(host.arm_calls, arms_before_end);
}

#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "web-video")
)))]
#[test]
fn live_stream_ends_while_paused_loading_and_before_element_creation() {
    let t0 = rune_core::time::now();
    let src = live_source();

    // 1. Ends before any element is created -> zero create_element calls, still releases slot.
    let mut c = live_control();
    let mut host = LiveFakeHost::new(true);
    host.ended = true;
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Ended);
    assert!(host.create_calls.is_empty());
    assert_eq!(host.drop_calls, 1);

    // 2. Ends while Loading (before metadata) -> Ended (not Loading or timeout Failed) and drops.
    let mut c = live_control();
    let mut host = LiveFakeHost::new(true);
    assert!(run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Loading);
    host.ended = true;
    assert!(!run_web_turn(
        &mut c,
        &src,
        &[],
        &mut host,
        t0 + Duration::from_secs(60),
        true
    ));
    assert_eq!(c.state(), PlayerState::Ended);
    assert!(!host.exists);
    assert_eq!(next_due(&c, true, t0), None);

    // 3. Ends while paused in Ready -> transitions to Ended without looping or dropping element.
    let mut c = live_control();
    let mut host = LiveFakeHost::new(true);
    host.ready_state = HAVE_METADATA;
    host.duration = f64::INFINITY;
    host.size = (640, 360);
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Ready);
    assert_eq!(c.duration, None);
    host.ended = true;
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Ended);
    assert_eq!(host.stop_live_ended_calls, 1);
    assert!(!host.liveness_poll);
    assert!(host.exists);
}

#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "web-video")
)))]
#[test]
fn paused_live_stream_polls_liveness_and_ends_on_programmatic_track_termination() {
    assert_eq!(LIVE_LIVENESS_POLL, Duration::from_millis(1000));
    let t0 = rune_core::time::now();
    let src = live_source();
    let live_snap = StreamTrackSnapshot {
        active: Some(true),
        video_total: 1,
        video_live: 1,
    };

    // 1. Programmatic `track.stop()` while paused with remaining live audio (no DOM events).
    let mut c = live_control();
    let mut host = LiveFakeHost::new(true);
    host.stream_snapshot = Some(live_snap);
    assert!(!needs_live_liveness_poll(&c));

    // Loading arms the fallback timer without waiting for the full load timeout.
    assert!(run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Loading);
    assert!(host.liveness_poll);

    // Ready while paused keeps `next_due == None` (no idle repaints) and leaves the timer armed.
    host.ready_state = HAVE_METADATA;
    host.duration = f64::INFINITY;
    host.size = (640, 360);
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert_eq!(c.state(), PlayerState::Ready);
    assert_eq!(next_due(&c, true, t0), None);
    assert!(host.liveness_poll);

    // `play()` clears the fallback timer; `pause()` re-arms it.
    step(&mut c, Event::Play);
    assert!(run_web_turn(&mut c, &src, &[], &mut host, t0, false));
    assert_eq!(c.state(), PlayerState::Playing);
    assert!(!host.liveness_poll);

    step(&mut c, Event::Pause);
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t0, false));
    assert_eq!(c.state(), PlayerState::Ready);
    assert!(host.liveness_poll);

    // Video track stops programmatically while audio keeps `active == true`.
    host.stream_snapshot = Some(StreamTrackSnapshot {
        active: Some(true),
        video_total: 1,
        video_live: 0,
    });
    let t1 = t0 + LIVE_LIVENESS_POLL;
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t1, false));
    assert_eq!(c.state(), PlayerState::Ended);
    assert_eq!(host.stop_live_ended_calls, 1);
    assert!(!host.liveness_poll);
    assert!(host.exists);
    assert_eq!(next_due(&c, true, t1), None);

    // Ended stream remains non-restartable and does not re-arm the timer on `play()`.
    step(&mut c, Event::Play);
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t1, false));
    assert_eq!(c.state(), PlayerState::Ended);
    assert!(!host.liveness_poll);

    // 2. Programmatic `removeTrack()` while paused with remaining live audio.
    let mut c = live_control();
    let mut host = LiveFakeHost::new(true);
    host.stream_snapshot = Some(live_snap);
    host.ready_state = HAVE_METADATA;
    host.duration = f64::INFINITY;
    host.size = (640, 360);
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert!(host.liveness_poll);
    host.stream_snapshot = Some(StreamTrackSnapshot {
        active: Some(true),
        video_total: 0,
        video_live: 0,
    });
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t1, false));
    assert_eq!(c.state(), PlayerState::Ended);
    assert!(!host.liveness_poll);

    // 3. Programmatic `track.stop()` while paused in Loading ends immediately on the poll tick.
    let mut c = live_control();
    let mut host = LiveFakeHost::new(true);
    host.stream_snapshot = Some(live_snap);
    assert!(run_web_turn(&mut c, &src, &[], &mut host, t0, true));
    assert!(host.liveness_poll);
    host.stream_snapshot = Some(StreamTrackSnapshot {
        active: Some(true),
        video_total: 1,
        video_live: 0,
    });
    assert!(!run_web_turn(&mut c, &src, &[], &mut host, t1, false));
    assert_eq!(c.state(), PlayerState::Ended);
    assert!(!host.exists);
    assert!(!host.liveness_poll);

    // 4. Non-live paused video never arms the live liveness timer.
    let mut regular = Control::default();
    let mut host = LiveFakeHost::new(true);
    host.ready_state = HAVE_METADATA;
    host.duration = 10.0;
    host.size = (640, 360);
    let url = MediaSource::Url("https://cdn.example.com/clip.mp4".into());
    assert!(!run_web_turn(&mut regular, &url, &[], &mut host, t0, true));
    assert_eq!(regular.state(), PlayerState::Ready);
    assert!(!needs_live_liveness_poll(&regular));
    assert!(!host.liveness_poll);
}
