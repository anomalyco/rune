//! Buffering classification, stall watchdog, and turn-sync tests for the Linux GStreamer backend.

use super::super::phases::{Event, Item, step};
use super::super::{Control, Kind, MediaSource, MediaStream, Meta, PlayerState};
use super::lifecycle::{
    BufferingInput, MIN_STALL_WAIT, StallWatch, classify_buffering, is_buffering_percent,
    is_local_file_media_source, stall_threshold,
};
use super::state::{DecodedFrame, LinuxMediaHost, run_linux_turn};
use rune_core::time::Instant;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
struct BufferingGstHost {
    running: bool,
    item: Option<Item>,
    meta: Option<Meta>,
    current_time: f64,
    seeking: bool,
    ended: bool,
    buffering: bool,
}

impl LinuxMediaHost for BufferingGstHost {
    fn has_worker(&self) -> bool {
        self.running
    }

    fn start_worker(
        &mut self,
        _: &MediaSource,
        _: &[(String, String)],
        _: Kind,
        _: bool,
        _: bool,
        _: f32,
        _: Option<&str>,
    ) -> Result<(), String> {
        self.running = true;
        Ok(())
    }

    fn stop_worker(&mut self) {
        self.running = false;
    }

    fn item(&self) -> Item {
        self.item.clone().unwrap_or(Item::Loading)
    }

    fn meta(&self) -> Option<Meta> {
        self.meta
    }

    fn set_muted(&mut self, _: bool) {}
    fn set_volume(&mut self, _: f32) {}
    fn seek_to(&mut self, at: f64, _: bool, _: f32) {
        self.current_time = at;
        self.seeking = true;
    }
    fn set_rate(&mut self, _: f32) {}
    fn restart(&mut self, _: f32) {
        self.current_time = 0.0;
        self.ended = false;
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
    fn buffering(&self) -> bool {
        self.buffering
    }
    fn note_pulled(&mut self, _: Instant) {}
    fn take_frame(&mut self, _: &mut dyn FnMut() -> u64) -> Option<(DecodedFrame, f64, u64)> {
        None
    }
    fn push_frame(&mut self, _: DecodedFrame, _: u64) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn local_file_source_and_buffering_percent_classification() {
    assert!(is_local_file_media_source(&MediaSource::File(PathBuf::from("/tmp/clip.mp4"))));
    assert!(is_local_file_media_source(&MediaSource::Url("file:///tmp/clip.mp4".into())));
    assert!(is_local_file_media_source(&MediaSource::Url("  FILE:///tmp/clip.mp4".into())));
    assert!(!is_local_file_media_source(&MediaSource::Url("http://127.0.0.1:8000/slow.mp4".into())));
    assert!(!is_local_file_media_source(&MediaSource::Url("https://example.com/slow.mp4".into())));
    let stream = MediaStream::from_bytes(Arc::from([1u8, 2, 3, 4]), "video/mp4", "mp4");
    assert!(!is_local_file_media_source(&MediaSource::Stream(stream)));

    assert!(is_buffering_percent(0));
    assert!(is_buffering_percent(99));
    assert!(!is_buffering_percent(100));
    assert!(!is_buffering_percent(105));
}

#[test]
fn classify_buffering_covers_preroll_gst_seek_stall_and_suppressions() {
    let ready_remote = BufferingInput { ready: true, ..BufferingInput::default() };
    assert!(!classify_buffering(ready_remote));
    assert!(classify_buffering(BufferingInput { ready: false, ..ready_remote }));
    assert!(classify_buffering(BufferingInput { reopening: true, ..ready_remote }));
    assert!(classify_buffering(BufferingInput { gst_buffering: true, ..ready_remote }));
    assert!(classify_buffering(BufferingInput { seeking: true, ..ready_remote }));
    assert!(classify_buffering(BufferingInput { stalled: true, ..ready_remote }));

    // Local files do not treat brief seeks or VFR idle gaps as network buffering.
    let ready_local = BufferingInput { ready: true, local_file: true, ..BufferingInput::default() };
    assert!(!classify_buffering(BufferingInput { seeking: true, ..ready_local }));
    assert!(!classify_buffering(BufferingInput { stalled: true, ..ready_local }));
    assert!(classify_buffering(BufferingInput { gst_buffering: true, ..ready_local }));

    // Error, EOS, and muted-undrawn auto-pause always suppress buffering.
    let busy = BufferingInput {
        ready: false,
        gst_buffering: true,
        seeking: true,
        stalled: true,
        ..BufferingInput::default()
    };
    assert!(!classify_buffering(BufferingInput { has_error: true, ..busy }));
    assert!(!classify_buffering(BufferingInput { eos: true, ..busy }));
    assert!(!classify_buffering(BufferingInput { undrawn_paused: true, ..busy }));
}

#[test]
fn stall_watch_scales_with_frame_duration_and_tracks_samples_and_audio_position() {
    assert_eq!(stall_threshold(Some(1.0 / 30.0), 1.0), MIN_STALL_WAIT);
    assert!(stall_threshold(Some(1.0), 1.0) >= Duration::from_millis(2200));
    assert!(stall_threshold(Some(0.5), 0.5) >= Duration::from_millis(2200));

    let t0 = rune_core::time::now();
    let mut watch = StallWatch::default();
    assert!(!watch.poll_idle(t0, MIN_STALL_WAIT));
    assert!(!watch.poll_idle(t0 + Duration::from_millis(200), MIN_STALL_WAIT));
    assert!(!watch.is_stalled());
    assert!(watch.poll_idle(t0 + MIN_STALL_WAIT, MIN_STALL_WAIT));
    assert!(watch.is_stalled());
    // Repeated idle polls do not report another transition.
    assert!(!watch.poll_idle(t0 + Duration::from_secs(1), MIN_STALL_WAIT));
    // A new sample clears the stall once.
    assert!(watch.note_sample(t0 + Duration::from_secs(2)));
    assert!(!watch.is_stalled());
    assert!(!watch.note_sample(t0 + Duration::from_secs(2)));

    // Audio position tracking enters stall when frozen and clears when advancing.
    watch.reset();
    assert!(!watch.note_position(1.0, t0, MIN_STALL_WAIT));
    assert!(!watch.note_position(1.0, t0 + Duration::from_millis(100), MIN_STALL_WAIT));
    assert!(watch.note_position(1.0, t0 + MIN_STALL_WAIT, MIN_STALL_WAIT));
    assert!(watch.is_stalled());
    assert!(watch.note_position(1.2, t0 + Duration::from_millis(500), MIN_STALL_WAIT));
    assert!(!watch.is_stalled());
}

#[test]
fn linux_turn_syncs_buffering_and_bumps_generation_on_change() {
    let source = MediaSource::Url("http://127.0.0.1:8000/slow.mp4".into());
    let now = rune_core::time::now();
    let mut ctl = Control { kind: Kind::Video, ..Control::default() };
    let mut host = BufferingGstHost { buffering: true, ..BufferingGstHost::default() };

    // Paused while loading does not report buffering.
    run_linux_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(!ctl.buffering);

    // Playing while prerolling reports buffering.
    step(&mut ctl, Event::Play);
    run_linux_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(ctl.buffering);

    // Ready and no longer buffering clears the flag and keeps state() == Playing.
    host.item = Some(Item::Ready);
    host.meta = Some(Meta {
        duration: 40.0,
        size: Some((640, 360)),
        frame: Some(1.0 / 30.0),
        sound: false,
    });
    host.buffering = false;
    run_linux_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert!(!ctl.buffering);

    // Mid-stream stall bumps generation once and keeps state() == Playing.
    let before = ctl.generation;
    host.buffering = true;
    run_linux_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert!(ctl.buffering);
    assert_ne!(ctl.generation, before);
    let stalled_gen = ctl.generation;
    run_linux_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.generation, stalled_gen);

    // Pausing clears buffering even while the worker still reports buffering.
    step(&mut ctl, Event::Pause);
    run_linux_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(!ctl.buffering);

    // Resuming re-reports buffering; EOS clears it.
    step(&mut ctl, Event::Play);
    run_linux_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(ctl.buffering);
    host.current_time = 40.0;
    host.ended = true;
    host.buffering = false;
    run_linux_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.state(), PlayerState::Ended);
    assert!(!ctl.buffering);
}
