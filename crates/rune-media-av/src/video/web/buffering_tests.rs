//! Buffering classification and turn-sync tests for the web (`HTMLMediaElement`) backend.

use super::state::*;
use crate::video::phases::{Event, Item, step};
use crate::video::{Control, Kind, MediaSource, Meta, PlayerState};

#[derive(Default)]
struct BufferingHost {
    exists: bool,
    ready_state: u16,
    duration: f64,
    size: (u32, u32),
    current_time: f64,
    seeking: bool,
    ended: bool,
    waiting: bool,
    error: Option<(u16, String)>,
}

impl BufferingHost {
    fn new() -> Self {
        Self { duration: f64::NAN, ..Self::default() }
    }
}

impl WebMediaHost for BufferingHost {
    fn has_element(&self) -> bool {
        self.exists
    }

    fn create_element(&mut self, _: &str, _: Kind, _: bool, _: f32) -> Result<(), String> {
        self.exists = true;
        Ok(())
    }

    fn drop_element(&mut self) {
        self.exists = false;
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

    fn set_muted(&mut self, _: bool) {}
    fn set_volume(&mut self, _: f32) {}
    fn seek_to(&mut self, at: f64, _: bool) {
        self.current_time = at;
        self.seeking = true;
    }
    fn set_rate(&mut self, rate: f32) {
        if rate <= 0.0 {
            self.waiting = false;
        }
    }
    fn restart(&mut self, _: f32) {
        self.current_time = 0.0;
        self.ended = false;
    }
    fn prime_play(&mut self, _: f32) {}
    fn cancel_prime_play(&mut self) {
        self.waiting = false;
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
        classify_buffering(self.error.is_some(), self.ended, self.ready_state, self.waiting)
    }
    fn arm_video_frame(&mut self) {}
    fn maybe_push_frame(&mut self, _: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String> {
        Ok(None)
    }
}

#[test]
fn classify_buffering_and_waiting_event_latch() {
    assert!(classify_buffering(false, false, 0, false));
    assert!(classify_buffering(false, false, HAVE_METADATA, false));
    assert!(classify_buffering(false, false, HAVE_CURRENT_DATA, false));
    assert!(!classify_buffering(false, false, HAVE_FUTURE_DATA, false));
    assert!(!classify_buffering(false, false, 4, false));
    assert!(classify_buffering(false, false, HAVE_FUTURE_DATA, true));
    assert!(!classify_buffering(true, false, 0, true));
    assert!(!classify_buffering(false, true, 0, true));

    // `stalled` does not latch waiting on its own (buffer may still hold future data).
    assert!(!next_waiting_flag(false, "stalled"));
    assert!(next_waiting_flag(false, "waiting"));
    assert!(next_waiting_flag(true, "stalled"));
    assert!(next_waiting_flag(true, "seeking"));
    for clear in ["playing", "canplay", "canplaythrough", "pause", "ended", "error"] {
        assert!(!next_waiting_flag(true, clear), "{clear} should clear waiting");
    }
}

#[test]
fn web_turn_syncs_buffering_and_bumps_generation_on_change() {
    let source = MediaSource::Url("https://example.com/slow.mp4".into());
    let now = rune_core::time::now();
    let mut ctl = Control { kind: Kind::Video, ..Control::default() };
    let mut host = BufferingHost::new();

    // Paused while loading is not buffering.
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(!ctl.buffering);

    // Playing while metadata is still loading is buffering.
    step(&mut ctl, Event::Play);
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(ctl.buffering);

    // Metadata + HAVE_CURRENT_DATA (no next frame yet) stays buffering while state is Playing.
    host.duration = 40.0;
    host.size = (640, 360);
    host.ready_state = HAVE_CURRENT_DATA;
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert!(ctl.buffering);

    // Reaching HAVE_FUTURE_DATA clears buffering and bumps generation once.
    let before = ctl.generation;
    host.ready_state = HAVE_FUTURE_DATA;
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(!ctl.buffering);
    assert_ne!(ctl.generation, before);
    let steady = ctl.generation;
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.generation, steady);

    // Browser `waiting` event re-enters buffering while keeping state() == Playing.
    host.waiting = next_waiting_flag(host.waiting, "waiting");
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.state(), PlayerState::Playing);
    assert!(ctl.buffering);
    assert_ne!(ctl.generation, steady);

    // `playing` event clears buffering.
    host.waiting = next_waiting_flag(host.waiting, "playing");
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(!ctl.buffering);

    // Autoplay rejection clears buffering when reverting to paused.
    host.ready_state = HAVE_CURRENT_DATA;
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(ctl.buffering);
    assert!(apply_play_error(&mut ctl, PlayErrorAction::Pause));
    assert!(!ctl.buffering);
    assert!(ctl.autoplay_blocked);

    // Ending and erroring clear buffering.
    step(&mut ctl, Event::Play);
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(ctl.buffering);
    host.current_time = 40.0;
    host.ended = true;
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert_eq!(ctl.state(), PlayerState::Ended);
    assert!(!ctl.buffering);

    step(&mut ctl, Event::Play);
    host.ended = false;
    host.error = Some((2, "dropped".into()));
    run_web_turn(&mut ctl, &source, &[], &mut host, now, false);
    assert!(matches!(ctl.state(), PlayerState::Failed(_)));
    assert!(!ctl.buffering);
}
