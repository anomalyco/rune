use super::*;
use crate::video::phases::{Event, Item, step};
use crate::video::turn::{Port, turn};
use crate::video::{Control, Kind, Meta};
use rune_core::machine::Attempt;

#[test]
fn can_use_native_looper_guards_duration() {
    assert!(!can_use_native_looper(0.0, 0.0));
    assert!(!can_use_native_looper(-1.0, 3.0));
    assert!(!can_use_native_looper(f64::NAN, 3.0));
    assert!(!can_use_native_looper(f64::INFINITY, 3.0));
    assert!(!can_use_native_looper(MIN_LOOPER_DURATION, MIN_LOOPER_DURATION));
    assert!(!can_use_native_looper(3.0, 0.01));
    // `AVPlayerItem.duration` can still be indefinite (mapped to 0.0) on the first ReadyToPlay.
    assert!(can_use_native_looper(3.0, 0.0));
    assert!(can_use_native_looper(3.0, 3.0));
}

#[test]
fn should_attach_looper_now_only_when_idle_at_start() {
    assert!(should_attach_looper_now(true, false, false, 0.0, false, 0.0));
    assert!(should_attach_looper_now(true, false, false, 0.0, false, 0.0005));
    assert!(should_attach_looper_now(true, false, false, 0.0, false, f64::NAN));
    // Not wanted, already active, or previously failed.
    assert!(!should_attach_looper_now(false, false, false, 0.0, false, 0.0));
    assert!(!should_attach_looper_now(true, true, false, 0.0, false, 0.0));
    assert!(!should_attach_looper_now(true, false, true, 0.0, false, 0.0));
    // Defer when already playing, seeking, or positioned mid-clip so the current pass doesn't hitch.
    assert!(!should_attach_looper_now(true, false, false, 1.0, false, 0.0));
    assert!(!should_attach_looper_now(true, false, false, 0.0, true, 0.0));
    assert!(!should_attach_looper_now(true, false, false, 0.0, false, 2.0));
}

#[test]
fn advance_loop_cursor_avoids_double_fire_and_catches_occluded_wraps() {
    let (mut item, mut count) = (0usize, 0isize);
    // Initial replica observation is not a wrap.
    assert!(!advance_loop_cursor(&mut item, &mut count, 0x1000, 0));
    assert_eq!((item, count), (0x1000, 0));
    // Same replica, same count.
    assert!(!advance_loop_cursor(&mut item, &mut count, 0x1000, 0));
    // Replica transitions one frame before `AVPlayerLooper.loopCount` increments.
    assert!(advance_loop_cursor(&mut item, &mut count, 0x2000, 0));
    assert!(!advance_loop_cursor(&mut item, &mut count, 0x2000, 1));
    // Next seam updates both together.
    assert!(advance_loop_cursor(&mut item, &mut count, 0x3000, 2));
    // Occluded for 3 full loops: lands back on the same replica with a higher loopCount.
    assert!(advance_loop_cursor(&mut item, &mut count, 0x3000, 5));
    assert!(!advance_loop_cursor(&mut item, &mut count, 0x3000, 5));
}

#[test]
fn stall_tracker_reset_on_loop_wrap_prevents_false_recreate() {
    let t0 = rune_core::time::now();
    let mut stalls = StallTracker::default();
    stalls.note_start(0.0, t0);
    stalls.note_frame(4.95, t0 + Duration::from_millis(4950));
    // Native loop wraps back to 0.0; resetting anchor keeps a 5 s clip healthy past MAX_PREROLL_GRACE.
    let wrap_at = t0 + Duration::from_millis(5000);
    stalls.note_start(0.0, wrap_at);
    for step_idx in 1..=48u64 {
        let now = wrap_at + Duration::from_millis(step_idx * 100);
        let pos = step_idx as f64 * 0.1;
        let action = stalls.observe(StallSample {
            is_local_video: true,
            desired_rate: 1.0,
            current: pos,
            raw_item_time: Some(pos),
            duration: 5.0,
            did_play_to_end: false,
            pip_active: false,
            now,
        });
        assert_eq!(action, StallAction::None);
    }
}

struct LoopingPort {
    now: Instant,
    alive: bool,
    ready: bool,
    native_loop: bool,
    wrapped: bool,
    stopped: bool,
    current: f64,
    frame_time: f64,
    next_frame: Option<f64>,
    restarts: usize,
    events: Vec<&'static str>,
}

impl LoopingPort {
    fn new(now: Instant) -> Self {
        Self {
            now,
            alive: false,
            ready: false,
            native_loop: false,
            wrapped: false,
            stopped: false,
            current: 0.0,
            frame_time: 0.0,
            next_frame: None,
            restarts: 0,
            events: Vec::new(),
        }
    }
}

impl Port for LoopingPort {
    fn on_main(&mut self) -> bool { true }
    fn take_poster(&mut self) -> Option<(Attempt, Result<Meta, String>)> { None }
    fn show_poster(&mut self, _: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String> { Ok(None) }
    fn ask_poster(&mut self, _: f64, _: Attempt) {}
    fn make_player(&mut self) -> Result<Instant, String> {
        self.alive = true;
        Ok(self.now)
    }
    fn drop_player(&mut self) { self.alive = false; }
    fn unpark(&mut self) {}
    fn item(&self) -> Item { if self.ready { Item::Ready } else { Item::Loading } }
    fn orient(&mut self) {}
    fn item_facts(&self) -> Meta {
        Meta { duration: 3.0, size: Some((1920, 1080)), frame: Some(1.0 / 30.0), sound: true }
    }
    fn alive(&self) -> bool { self.alive }
    fn set_muted(&mut self, _: bool) {}
    fn set_volume(&mut self, _: f32) {}
    fn set_output_device(&mut self, _: Option<&str>) {}
    fn set_looping(&mut self, looping: bool) {
        self.native_loop = looping;
        self.events.push(if looping { "loop_on" } else { "loop_off" });
    }
    fn native_looping(&self) -> bool { self.native_loop }
    fn take_loop_wrap(&mut self) -> bool { std::mem::replace(&mut self.wrapped, false) }
    fn seek_to(&mut self, _: f64, _: bool) { self.events.push("seek"); }
    fn snap_for_step(&mut self, _: Attempt, _: i32) -> bool { false }
    fn step_by(&mut self, _: i32) -> bool { false }
    fn set_rate(&mut self, rate: f32) {
        self.events.push(if rate > 0.0 { "play" } else { "pause" });
    }
    fn restart(&mut self, _: f32) {
        self.restarts += 1;
        self.events.push("restart");
    }
    fn frame(&mut self, _: &mut dyn FnMut() -> u64) -> (f64, Result<Option<f64>, String>) {
        (self.frame_time, Ok(self.next_frame.take()))
    }
    fn current(&self) -> f64 { self.current }
    fn stopped(&mut self) -> bool { self.stopped }
}

#[test]
fn turn_keeps_native_loop_seam_gapless_and_falls_back_when_stopped() {
    let mut now = rune_core::time::now();
    let mut c = Control { kind: Kind::Video, looping: true, ..Control::default() };
    let mut port = LoopingPort::new(now);
    step(&mut c, Event::Play);

    // While still loading, `set_looping` waits until the item is ready (duration known).
    turn(&mut c, &mut port, now);
    assert!(port.events.is_empty());

    // Once ready, `set_looping(true)` runs before `set_rate(1.0)`.
    now += Duration::from_millis(16);
    port.now = now;
    port.ready = true;
    turn(&mut c, &mut port, now);
    assert_eq!(&port.events[..2], &["loop_on", "play"]);

    // A pull in the final millisecond must not trigger a pause-and-seek `Effect::Restart`.
    now += Duration::from_millis(2999);
    port.now = now;
    port.current = 2.9995;
    port.frame_time = 2.9995;
    let gen_before = c.generation;
    turn(&mut c, &mut port, now);
    assert_eq!(port.restarts, 0);
    assert!(!c.is_seeking());
    assert!((c.time - 2.9995).abs() < 1e-6);
    assert_eq!(c.generation, gen_before);

    // Native wrap to the next replica bumps `generation` and updates `time` without restarting.
    now += Duration::from_millis(16);
    port.now = now;
    port.current = 0.016;
    port.frame_time = 0.016;
    port.next_frame = Some(0.0);
    port.wrapped = true;
    turn(&mut c, &mut port, now);
    assert_eq!(port.restarts, 0);
    assert!(!c.is_seeking());
    assert!((c.time - 0.016).abs() < 1e-6);
    assert_eq!(c.generation, gen_before + 1);

    // If the native player unexpectedly stops at the end, `Effect::Restart` still recovers.
    now += Duration::from_millis(3000);
    port.now = now;
    port.current = 3.0;
    port.frame_time = 3.0;
    port.stopped = true;
    turn(&mut c, &mut port, now);
    assert_eq!(port.restarts, 1);
}
