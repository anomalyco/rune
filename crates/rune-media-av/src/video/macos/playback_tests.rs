use super::*;
use crate::video::phases::{Event, Item, step};
use crate::video::turn::{Port, turn};
use crate::video::{Control, Kind, Meta, PlayerState};
use rune_core::machine::Attempt;

#[test]
fn classify_never_treats_waiting_or_frame_zero_pause_as_ended() {
    // WaitingToPlayAtSpecifiedRate while starting up next to a paused player.
    assert_eq!(classify_playback(true, false, 0.0, false, 0.0, 65.0), PlaybackCheck::Running);
    assert_eq!(classify_playback(true, false, 1.0, false, 0.0, 65.0), PlaybackCheck::Running);
    // Transient Paused + rate 0 at frame 0 or mid-clip asks to re-apply rate, never Restart.
    assert_eq!(classify_playback(false, true, 0.0, false, 0.0, 65.0), PlaybackCheck::Resume);
    assert_eq!(classify_playback(false, true, 0.0, false, 12.5, 65.0), PlaybackCheck::Resume);
    // Playing with a positive rate is Running even if a stale end notification was set.
    assert_eq!(classify_playback(false, false, 1.0, true, 0.0, 65.0), PlaybackCheck::Running);
    // Stale end notification right after seeking a long clip back to 0.0 does not loop again.
    assert_eq!(classify_playback(false, true, 0.0, true, 0.0, 65.0), PlaybackCheck::Resume);
}

#[test]
fn classify_detects_genuine_end_via_notification_or_tail_position() {
    // Notification catches clips whose video ends slightly before container duration.
    assert_eq!(classify_playback(false, true, 0.0, true, 63.0, 65.0), PlaybackCheck::Ended);
    // Ultra-short clips can genuinely end while reporting current == 0.0.
    assert_eq!(classify_playback(false, true, 0.0, true, 0.0, 0.05), PlaybackCheck::Ended);
    // Tail fallback catches delayed notification delivery near the end of the clip.
    assert_eq!(classify_playback(false, true, 0.0, false, 0.95, 1.0), PlaybackCheck::Ended);
    assert_eq!(classify_playback(false, true, 0.0, false, 64.95, 65.0), PlaybackCheck::Ended);
    assert_eq!(classify_playback(false, true, 0.0, false, 64.5, 65.0), PlaybackCheck::Resume);
    // Indefinite/unknown/non-finite durations never falsely report near_clip_end.
    assert!(!near_clip_end(0.0, 0.0));
    assert!(!near_clip_end(0.0, 65.0));
    assert!(!near_clip_end(-0.1, 65.0));
    assert!(!near_clip_end(f64::NAN, 65.0));
    assert!(!near_clip_end(1.0, f64::INFINITY));
    assert!(!near_clip_end(1.0, 0.0));
}

#[test]
fn resume_retry_is_throttled() {
    let t0 = rune_core::time::now();
    assert!(resume_due(None, t0));
    assert!(!resume_due(Some(t0), t0));
    assert!(!resume_due(Some(t0), t0 + Duration::from_millis(50)));
    assert!(resume_due(Some(t0), t0 + RESUME_RETRY_INTERVAL));
}

#[test]
fn seek_done_retries_cancelled_and_short_exact_seeks_and_accepts_keyframe_seeks() {
    let t0 = rune_core::time::now();
    let mut pending = Some(PendingSeek {
        seq: 2,
        target: 3.43,
        exact: true,
        started: t0,
        play_after: Some(1.0),
        retries: 0,
    });
    // Superseded sequence numbers are ignored.
    assert_eq!(
        resolve_seek_done(&mut pending, 1, false, 0.0, 71.0, Some(1.0 / 60.0), t0),
        SeekDecision::Ignore
    );
    // Cancelled seek retries once.
    assert_eq!(
        resolve_seek_done(&mut pending, 2, false, 0.0, 71.0, Some(1.0 / 60.0), t0 + Duration::from_millis(5)),
        SeekDecision::Retry { seq: 2, target: 3.43, exact: true }
    );
    // Exact seek landing at 0.0 or short at keyframe 1.32 retries instead of starting short.
    assert_eq!(
        resolve_seek_done(&mut pending, 2, true, 0.0, 71.0, Some(1.0 / 60.0), t0 + Duration::from_millis(10)),
        SeekDecision::Retry { seq: 2, target: 3.43, exact: true }
    );
    assert_eq!(
        resolve_seek_done(&mut pending, 2, true, 1.32, 71.0, Some(1.0 / 60.0), t0 + Duration::from_millis(15)),
        SeekDecision::Retry { seq: 2, target: 3.43, exact: true }
    );
    // Exact seek landing within tolerance completes and returns the deferred playback rate.
    assert_eq!(
        resolve_seek_done(&mut pending, 2, true, 3.42, 71.0, Some(1.0 / 60.0), t0 + Duration::from_millis(20)),
        SeekDecision::Done { play_after: Some(1.0), floor: 3.43, drifted: false }
    );
    assert!(pending.is_none());

    // Non-numeric (NaN) currentTime on an exact seek retries instead of silently accepting 0.0.
    let mut nan_seek = Some(PendingSeek {
        seq: 4,
        target: 3.43,
        exact: true,
        started: t0,
        play_after: Some(1.0),
        retries: 0,
    });
    assert_eq!(
        resolve_seek_done(&mut nan_seek, 4, true, f64::NAN, 71.0, Some(1.0 / 60.0), t0),
        SeekDecision::Retry { seq: 4, target: 3.43, exact: true }
    );

    // Exhausting MAX_SEEK_RETRIES stops retrying and preserves target floor with drifted=true.
    let mut stuck = Some(PendingSeek {
        seq: 5,
        target: 3.43,
        exact: true,
        started: t0,
        play_after: Some(1.5),
        retries: MAX_SEEK_RETRIES,
    });
    assert_eq!(
        resolve_seek_done(&mut stuck, 5, true, 1.32, 71.0, Some(1.0 / 60.0), t0),
        SeekDecision::Done { play_after: Some(1.5), floor: 3.43, drifted: true }
    );

    // Coarse keyframe seek (`exact: false`) accepts an earlier keyframe and floors at landed pos.
    let mut fast = Some(PendingSeek {
        seq: 7,
        target: 3.43,
        exact: false,
        started: t0,
        play_after: Some(1.0),
        retries: 0,
    });
    assert_eq!(
        resolve_seek_done(&mut fast, 7, true, 1.32, 71.0, Some(1.0 / 60.0), t0),
        SeekDecision::Done { play_after: Some(1.0), floor: 1.32, drifted: false }
    );

    // A low-fps clip uses its frame duration as tolerance floor (e.g. 0.25 s on 4 fps).
    let mut low_fps = Some(PendingSeek {
        seq: 8,
        target: 0.43,
        exact: true,
        started: t0,
        play_after: None,
        retries: 0,
    });
    assert_eq!(
        resolve_seek_done(&mut low_fps, 8, true, 0.25, 1.0, Some(0.25), t0),
        SeekDecision::Done { play_after: None, floor: 0.43, drifted: false }
    );

    // Timeout fallback releases a dropped AVFoundation callback and preserves target + play_after.
    let mut dropped = Some(PendingSeek {
        seq: 9,
        target: 2.0,
        exact: true,
        started: t0,
        play_after: Some(1.0),
        retries: 0,
    });
    assert_eq!(expire_pending_seek(&mut dropped, t0 + Duration::from_secs(1)), None);
    assert_eq!(
        expire_pending_seek(&mut dropped, t0 + SEEK_SETTLE_TIMEOUT),
        Some(ExpiredSeek { play_after: Some(1.0), floor: 2.0, exact: true })
    );
    assert!(dropped.is_none());
}

#[test]
fn stall_tracker_nudges_recreates_with_cap_and_ignores_remote_buffering() {
    let t0 = rune_core::time::now();
    let mut tracker = StallTracker::default();
    let sample = |is_local_video, desired_rate, current, now| StallSample {
        is_local_video,
        desired_rate,
        current,
        raw_item_time: Some(current),
        duration: 71.0,
        did_play_to_end: false,
        pip_active: false,
        now,
    };

    // Remote URLs never recreate during buffering.
    assert_eq!(tracker.observe(sample(false, 1.0, 0.0, t0)), StallAction::None);
    assert_eq!(tracker.observe(sample(false, 1.0, 0.0, t0 + Duration::from_secs(5))), StallAction::None);

    // Local video starts at 0.0 and stays frozen (even with duplicate frame 0 pushes).
    tracker.note_start(0.0, t0);
    assert_eq!(tracker.observe(sample(true, 1.0, 0.0, t0 + Duration::from_millis(100))), StallAction::None);
    tracker.note_frame(0.0, t0 + Duration::from_millis(150));
    assert_eq!(tracker.observe(sample(true, 1.0, 0.0, t0 + STALL_NUDGE_DELAY)), StallAction::Nudge);
    // Nudge fires once per frozen stretch.
    assert_eq!(tracker.observe(sample(true, 1.0, 0.0, t0 + Duration::from_millis(300))), StallAction::None);
    // Still frozen at STALL_RECREATE_DELAY -> Recreate #1.
    assert_eq!(tracker.observe(sample(true, 1.0, 0.0, t0 + STALL_RECREATE_DELAY)), StallAction::Recreate);
    assert_eq!(tracker.recreates(), 1);

    // Carry recreate count into a fresh player that stalls again -> Recreate #2.
    let mut rebuilt = StallTracker::default();
    rebuilt.set_recreates(tracker.recreates());
    let t1 = t0 + STALL_RECREATE_DELAY + Duration::from_millis(50);
    rebuilt.note_start(0.0, t1);
    assert_eq!(rebuilt.observe(sample(true, 1.0, 0.0, t1 + STALL_RECREATE_DELAY)), StallAction::Recreate);
    assert_eq!(rebuilt.recreates(), MAX_STALL_RECREATES);

    // Third frozen stretch hits the cap: nudges once, never recreates infinitely.
    let t2 = t1 + STALL_RECREATE_DELAY + Duration::from_millis(50);
    rebuilt.note_start(0.0, t2);
    assert_eq!(rebuilt.observe(sample(true, 1.0, 0.0, t2 + STALL_NUDGE_DELAY)), StallAction::Nudge);
    assert_eq!(rebuilt.observe(sample(true, 1.0, 0.0, t2 + Duration::from_secs(3))), StallAction::None);

    // Genuine forward advance past STALL_RESET_ADVANCE restores the recreate budget.
    assert_eq!(rebuilt.observe(sample(true, 1.0, 0.30, t2 + Duration::from_secs(4))), StallAction::None);
    assert_eq!(rebuilt.recreates(), 0);

    // Half-speed playback doubles the nudge and recreate windows.
    let mut slow = StallTracker::default();
    slow.note_start(1.0, t0);
    assert_eq!(slow.observe(sample(true, 0.5, 1.0, t0 + STALL_NUDGE_DELAY)), StallAction::None);
    assert_eq!(slow.observe(sample(true, 0.5, 1.0, t0 + STALL_NUDGE_DELAY * 2)), StallAction::Nudge);
    assert_eq!(slow.observe(sample(true, 0.5, 1.0, t0 + STALL_RECREATE_DELAY)), StallAction::None);
    assert_eq!(slow.observe(sample(true, 0.5, 1.0, t0 + STALL_RECREATE_DELAY * 2)), StallAction::Recreate);

    // Near clip end never triggers recovery.
    let mut ending = StallTracker::default();
    ending.note_start(70.95, t0);
    assert_eq!(ending.observe(sample(true, 1.0, 70.95, t0 + Duration::from_secs(2))), StallAction::None);
}

/// Scripted `Port` mirroring `macos::port::Av`'s seek sequencing, `stopped()` classification,
/// and stall recovery behavior.
struct MockAv {
    meta: Meta,
    now: Instant,
    is_local: bool,
    alive: bool,
    waiting: bool,
    paused: bool,
    rate: f32,
    desired_rate: f32,
    last_resume: Option<Instant>,
    ended: bool,
    current: f64,
    item_time: f64,
    next_frame: Option<f64>,
    seek_seq: u64,
    pending_seek: Option<PendingSeek>,
    playback_floor: Option<PlaybackFloor>,
    shown_since_seek: Option<f64>,
    last_raw_item_time: Option<f64>,
    pending_recreates: u8,
    stalls: StallTracker,
    recreate: bool,
    resume_at: Option<f64>,
    restarts: usize,
    seek_calls: Vec<(f64, bool)>,
    rate_calls: Vec<f32>,
    pushed_pts: Vec<f64>,
}

impl MockAv {
    fn new(duration: f64, now: Instant) -> Self {
        Self {
            meta: Meta { duration, size: Some((1194, 720)), frame: Some(1.0 / 29.97), sound: true },
            now,
            is_local: true,
            alive: false,
            waiting: false,
            paused: true,
            rate: 0.0,
            desired_rate: 0.0,
            last_resume: None,
            ended: false,
            current: 0.0,
            item_time: 0.0,
            next_frame: None,
            seek_seq: 0,
            pending_seek: None,
            playback_floor: None,
            shown_since_seek: None,
            last_raw_item_time: None,
            pending_recreates: 0,
            stalls: StallTracker::default(),
            recreate: false,
            resume_at: None,
            restarts: 0,
            seek_calls: Vec::new(),
            rate_calls: Vec::new(),
            pushed_pts: Vec::new(),
        }
    }

    fn complete_seek(&mut self, seq: u64, finished: bool, landed_current: f64) -> SeekDecision {
        self.current = landed_current;
        let decision = resolve_seek_done(
            &mut self.pending_seek,
            seq,
            finished,
            self.current,
            self.meta.duration,
            self.meta.frame,
            self.now,
        );
        match decision {
            SeekDecision::Ignore => {}
            SeekDecision::Retry { target, exact, .. } => {
                self.seek_calls.push((target, exact));
            }
            SeekDecision::Done { play_after, floor, drifted } => {
                self.playback_floor = PlaybackFloor::new(floor, drifted);
                self.last_raw_item_time = None;
                if let Some(rate) = play_after
                    && self.desired_rate > 0.0
                {
                    self.last_resume = Some(self.now);
                    self.stalls.note_start(floor, self.now);
                    self.rate_calls.push(rate);
                }
            }
        }
        decision
    }

    /// Mirrors `macos::pull`'s in-place teardown after `av.recreate == true`.
    fn apply_recreate(&mut self, c: &mut Control) {
        assert!(self.recreate);
        self.pending_recreates = self.stalls.recreates();
        if c.pending.is_none()
            && let Some(at) = self.resume_at.take()
        {
            c.time = c.clamp_time(c.time.max(at));
        }
        step(c, Event::Parked);
        self.alive = false;
        self.recreate = false;
        self.pending_seek = None;
        self.playback_floor = None;
        self.shown_since_seek = None;
        self.last_raw_item_time = None;
        self.desired_rate = 0.0;
        self.rate = 0.0;
        self.paused = true;
        self.stalls = StallTracker::default();
    }
}

impl Port for MockAv {
    fn on_main(&mut self) -> bool { true }
    fn take_poster(&mut self) -> Option<(Attempt, Result<Meta, String>)> { None }
    fn show_poster(&mut self, _: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String> { Ok(None) }
    fn ask_poster(&mut self, _: f64, _: Attempt) {}
    fn make_player(&mut self) -> Result<Instant, String> {
        self.alive = true;
        self.stalls.set_recreates(self.pending_recreates);
        Ok(self.now)
    }
    fn drop_player(&mut self) { self.alive = false; }
    fn unpark(&mut self) {}
    fn item(&self) -> Item { Item::Ready }
    fn orient(&mut self) {}
    fn item_facts(&self) -> Meta { self.meta }
    fn alive(&self) -> bool { self.alive }
    fn set_muted(&mut self, _: bool) {}
    fn set_volume(&mut self, _: f32) {}
    fn set_output_device(&mut self, _: Option<&str>) {}
    fn seek_to(&mut self, at: f64, exact: bool) {
        self.ended = false;
        self.playback_floor = None;
        self.shown_since_seek = None;
        self.last_raw_item_time = None;
        self.seek_seq = self.seek_seq.wrapping_add(1);
        let play_after = (self.desired_rate > 0.0).then_some(self.desired_rate);
        self.pending_seek = Some(PendingSeek {
            seq: self.seek_seq,
            target: at,
            exact,
            started: self.now,
            play_after,
            retries: 0,
        });
        self.stalls.note_seek_started();
        self.paused = true;
        self.rate = 0.0;
        self.seek_calls.push((at, exact));
    }
    fn snap_for_step(&mut self, _: Attempt, _: i32) -> bool { false }
    fn step_by(&mut self, _: i32) -> bool { false }
    fn set_rate(&mut self, rate: f32) {
        self.desired_rate = rate.max(0.0);
        if rate > 0.0 {
            self.ended = false;
            if let Some(pending) = self.pending_seek.as_mut() {
                pending.play_after = Some(rate);
                return;
            }
            let floor = self.playback_floor.map_or(self.current, |f| f.target().max(self.current));
            if self.playback_floor.is_none_or(|f| self.current > f.target()) {
                self.playback_floor = PlaybackFloor::new(floor, false);
            }
            self.last_raw_item_time = None;
            self.last_resume = Some(self.now);
            self.stalls.note_start(floor, self.now);
        } else {
            if let Some(pending) = self.pending_seek.as_mut() {
                pending.play_after = None;
            }
            self.last_raw_item_time = None;
            self.last_resume = None;
            self.pending_recreates = 0;
            self.stalls.note_paused();
            self.paused = true;
            self.rate = 0.0;
        }
        self.rate_calls.push(rate);
    }
    fn restart(&mut self, rate: f32) {
        self.restarts += 1;
        self.ended = false;
        self.playback_floor = None;
        self.shown_since_seek = None;
        self.last_raw_item_time = None;
        self.desired_rate = rate.max(0.0);
        self.seek_seq = self.seek_seq.wrapping_add(1);
        self.pending_seek = Some(PendingSeek {
            seq: self.seek_seq,
            target: 0.0,
            exact: true,
            started: self.now,
            play_after: (rate > 0.0).then_some(rate),
            retries: 0,
        });
        self.stalls.note_seek_started();
        self.current = 0.0;
        self.item_time = 0.0;
        self.seek_calls.push((0.0, true));
    }
    fn frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> (f64, Result<Option<f64>, String>) {
        if let Some(expired) = expire_pending_seek(&mut self.pending_seek, self.now) {
            let floor = if expired.exact { expired.floor } else { self.current.max(0.0) };
            self.playback_floor = PlaybackFloor::new(floor, true);
            self.last_raw_item_time = None;
            if let Some(rate) = expired.play_after
                && self.desired_rate > 0.0
            {
                self.last_resume = Some(self.now);
                self.stalls.note_start(floor.max(self.current), self.now);
                self.rate_calls.push(rate);
            }
        }
        if let Some(pending) = self.pending_seek {
            return (pending.target, Ok(None));
        }
        let raw_secs = self.item_time.is_finite().then_some(self.item_time);
        let cur_secs = self.current.is_finite().then_some(self.current);
        let playing = self.desired_rate > 0.0;
        self.last_raw_item_time = raw_secs;
        let landed = self.next_frame.take().inspect(|&pts| {
            let _id = next_id();
            self.pushed_pts.push(pts);
            self.shown_since_seek = Some(pts);
            if playing && self.playback_floor.as_mut().is_some_and(|f| f.note_frame(pts)) {
                self.playback_floor = None;
            }
            self.stalls.note_frame(pts, self.now);
        });
        if playing && self.playback_floor.is_some_and(|f| f.clocks_caught_up(raw_secs, cur_secs)) {
            self.playback_floor = None;
        }
        (resolve_frame_time(raw_secs, cur_secs, playing, self.playback_floor.map(PlaybackFloor::target)), Ok(landed))
    }
    fn current(&self) -> f64 { self.current }
    fn stopped(&mut self) -> bool {
        if self.pending_seek.is_some() {
            return false;
        }
        let check = classify_playback(
            self.waiting,
            self.paused,
            self.rate,
            self.ended,
            self.current,
            self.meta.duration,
        );
        match check {
            PlaybackCheck::Running => {
                if self.ended && !self.waiting && !self.paused && self.rate > 0.0 {
                    self.ended = false;
                }
                match self.stalls.observe(StallSample {
                    is_local_video: self.is_local,
                    desired_rate: self.desired_rate,
                    current: self.current,
                    raw_item_time: self.last_raw_item_time,
                    duration: self.meta.duration,
                    did_play_to_end: self.ended,
                    pip_active: false,
                    now: self.now,
                }) {
                    StallAction::None => {}
                    StallAction::Nudge => {
                        self.last_resume = Some(self.now);
                        self.rate_calls.push(self.desired_rate);
                    }
                    StallAction::Recreate => {
                        self.recreate = true;
                        self.resume_at = Some(recreate_resume_time(
                            0.0,
                            self.current,
                            self.playback_floor.map(PlaybackFloor::target),
                            self.shown_since_seek,
                        ));
                    }
                }
                false
            }
            PlaybackCheck::Ended => true,
            PlaybackCheck::Resume => {
                if self.ended {
                    self.ended = false;
                }
                match self.stalls.observe(StallSample {
                    is_local_video: self.is_local,
                    desired_rate: self.desired_rate,
                    current: self.current,
                    raw_item_time: self.last_raw_item_time,
                    duration: self.meta.duration,
                    did_play_to_end: self.ended,
                    pip_active: false,
                    now: self.now,
                }) {
                    StallAction::Recreate => {
                        self.recreate = true;
                        self.resume_at = Some(recreate_resume_time(
                            0.0,
                            self.current,
                            self.playback_floor.map(PlaybackFloor::target),
                            self.shown_since_seek,
                        ));
                        return false;
                    }
                    StallAction::Nudge | StallAction::None => {}
                }
                if self.desired_rate > 0.0 && resume_due(self.last_resume, self.now) {
                    self.last_resume = Some(self.now);
                    self.rate_calls.push(self.desired_rate);
                }
                false
            }
        }
    }
}

#[test]
fn second_player_does_not_restart_loop_on_frame_zero_while_first_stays_paused() {
    let mut now = rune_core::time::now();

    // Player 1 plays past frame 0, then pauses and stays alive with its paused state intact.
    let mut c1 = Control { kind: Kind::Video, looping: true, ..Control::default() };
    let mut av1 = MockAv::new(120.0, now);
    step(&mut c1, Event::Play);
    av1.paused = false;
    av1.rate = 1.0;
    av1.current = 4.2;
    av1.item_time = 4.2;
    av1.next_frame = Some(4.2);
    let _ = turn(&mut c1, &mut av1, now);
    assert_eq!(c1.state(), PlayerState::Playing);
    assert!((c1.time - 4.2).abs() < 1e-6);

    step(&mut c1, Event::Pause);
    now += Duration::from_millis(16);
    av1.now = now;
    let _ = turn(&mut c1, &mut av1, now);
    assert_eq!(c1.state(), PlayerState::Ready);
    assert!(c1.parkable());
    assert_eq!(c1.presented, Some(4.2));

    // Player 2 (looping) is told to play while Player 1 remains paused. Simulate AVPlayer
    // initially delivering frame 0 while reporting Paused + rate 0 (startup contention), then
    // WaitingToPlayAtSpecifiedRate, then actually advancing after a throttled retry.
    let mut c2 = Control { kind: Kind::Video, looping: true, ..Control::default() };
    let mut av2 = MockAv::new(65.0, now);
    av2.paused = true;
    av2.rate = 0.0;
    av2.next_frame = Some(0.0);
    step(&mut c2, Event::Play);
    let _ = turn(&mut c2, &mut av2, now);

    assert_eq!(c2.state(), PlayerState::Playing);
    assert_eq!(av2.restarts, 0, "must not spin Effect::Restart at frame 0");
    assert_eq!(av2.pushed_pts, vec![0.0]);
    assert_eq!(av2.rate_calls, vec![1.0], "no immediate duplicate setRate on the same frame");

    // Next 3 frames within RESUME_RETRY_INTERVAL: still no Restart, no duplicate frame 0 push.
    for _ in 0..3 {
        now += Duration::from_millis(16);
        av2.now = now;
        let _ = turn(&mut c2, &mut av2, now);
    }
    assert_eq!(av2.restarts, 0);
    assert_eq!(av2.pushed_pts, vec![0.0]);
    assert_eq!(av2.rate_calls, vec![1.0]);

    // Once RESUME_RETRY_INTERVAL elapses while still Paused + rate 0, rate is re-issued
    // without seeking back to 0.
    now += RESUME_RETRY_INTERVAL;
    av2.now = now;
    let _ = turn(&mut c2, &mut av2, now);
    assert_eq!(av2.restarts, 0);
    assert_eq!(av2.rate_calls, vec![1.0, 1.0]);

    // Transitions to WaitingToPlayAtSpecifiedRate past STALL_NUDGE_DELAY: local video gets
    // one playImmediatelyAtRate nudge instead of spinning silently forever.
    av2.paused = false;
    av2.waiting = true;
    now += RESUME_RETRY_INTERVAL;
    av2.now = now;
    let _ = turn(&mut c2, &mut av2, now);
    assert_eq!(av2.restarts, 0);
    assert_eq!(av2.rate_calls, vec![1.0, 1.0, 1.0]);
    assert!(!av2.recreate);

    // Playback begins advancing past frame 0.
    av2.waiting = false;
    av2.rate = 1.0;
    av2.current = 0.5;
    av2.item_time = 0.5;
    av2.next_frame = Some(0.5);
    now += Duration::from_millis(16);
    av2.now = now;
    let _ = turn(&mut c2, &mut av2, now);
    assert_eq!(c2.state(), PlayerState::Playing);
    assert!((c2.time - 0.5).abs() < 1e-6);
    assert_eq!(c2.presented, Some(0.5));
    assert_eq!(av2.restarts, 0);

    // Reaching the genuine end via AVPlayerItemDidPlayToEndTimeNotification loops cleanly once.
    av2.paused = true;
    av2.rate = 0.0;
    av2.current = 64.8;
    av2.item_time = 64.8;
    av2.ended = true;
    now += Duration::from_millis(16);
    av2.now = now;
    let _ = turn(&mut c2, &mut av2, now);
    assert_eq!(av2.restarts, 1);
    assert_eq!(c2.state(), PlayerState::Playing);
    assert_eq!(c2.time, 0.0);
    let restart_seq = av2.seek_seq;
    assert_eq!(
        av2.complete_seek(restart_seq, true, 0.0),
        SeekDecision::Done { play_after: Some(1.0), floor: 0.0, drifted: false }
    );

    // Non-looping player experiencing the same startup rate == 0 never prematurely hits Ended.
    let mut c3 = Control { kind: Kind::Video, looping: false, ..Control::default() };
    let mut av3 = MockAv::new(65.0, now);
    av3.paused = true;
    av3.rate = 0.0;
    av3.next_frame = Some(0.0);
    step(&mut c3, Event::Play);
    let _ = turn(&mut c3, &mut av3, now);
    assert_eq!(c3.state(), PlayerState::Playing);
    assert_eq!(c3.presented, Some(0.0));
    assert_eq!(av3.restarts, 0);

    // Player 1 stayed paused at its exact frame and timestamp the whole time.
    assert_eq!(c1.state(), PlayerState::Ready);
    assert!((c1.time - 4.2).abs() < 1e-6);
    assert_eq!(c1.presented, Some(4.2));
}

#[test]
fn seek_on_create_then_play_holds_target_suppresses_frame_zero_and_retries_short_landing() {
    let mut now = rune_core::time::now();
    let mut c = Control { kind: Kind::Video, ..Control::default() };
    let mut av = MockAv::new(71.0, now);

    // Issue #4176 repro: seek(3.43) right after creating a fresh Player, draw while paused
    // for 0.4 s (poster decode consumes pending seek while keeping c.time == 3.43), then play.
    step(&mut c, Event::Seek { to: 3.43, exact: true });
    let _ = turn(&mut c, &mut av, now);
    assert_eq!(c.time, 3.43);

    now += Duration::from_millis(400);
    av.now = now;
    step(&mut c, Event::Play);

    // Fresh AVPlayer becomes Ready with frame 0 already queued in AVPlayerItemVideoOutput.
    av.current = 0.0;
    av.item_time = 0.0;
    av.next_frame = Some(0.0);
    let _ = turn(&mut c, &mut av, now);

    assert_eq!(av.seek_calls, vec![(3.43, true)], "exact resume seek must be issued first");
    assert!(av.rate_calls.is_empty(), "must defer playback start until seek completes");
    assert!(av.pushed_pts.is_empty(), "pre-seek frame 0 must not be presented or clear Settle::Seeking");
    assert!(c.is_seeking(), "Settle::Seeking stays active while seek completion is pending");
    assert!((c.time - 3.43).abs() < 1e-6, "c.time must not be clobbered to 0.0");

    // Another pull while the seek is still running must keep rate deferred and ignore stalls.
    now += Duration::from_millis(250);
    av.now = now;
    let _ = turn(&mut c, &mut av, now);
    assert!(av.rate_calls.is_empty());
    assert!(!av.recreate);
    assert!((c.time - 3.43).abs() < 1e-6);

    // AVFoundation reports finished=true but landed short at keyframe 1.32: retry exact seek.
    let seq = av.seek_seq;
    assert_eq!(
        av.complete_seek(seq, true, 1.32),
        SeekDecision::Retry { seq, target: 3.43, exact: true }
    );
    assert_eq!(av.seek_calls.len(), 2);
    assert!(av.rate_calls.is_empty());

    // Retry lands accurately at 3.43: deferred playback starts now.
    assert_eq!(
        av.complete_seek(seq, true, 3.43),
        SeekDecision::Done { play_after: Some(1.0), floor: 3.43, drifted: false }
    );
    assert_eq!(av.rate_calls, vec![1.0]);

    av.paused = false;
    av.rate = 1.0;
    av.current = 3.46;
    av.item_time = 3.46;
    av.next_frame = Some(3.43);
    now += Duration::from_millis(16);
    av.now = now;
    let _ = turn(&mut c, &mut av, now);
    assert_eq!(c.state(), PlayerState::Playing);
    assert!(!c.is_seeking());
    assert_eq!(c.presented, Some(3.43));
    assert!((c.time - 3.46).abs() < 1e-6);
}

#[test]
fn frozen_local_video_signals_recreate_after_stall_delay_even_when_waiting_or_playing() {
    let mut now = rune_core::time::now();
    let mut c = Control { kind: Kind::Video, ..Control::default() };
    let mut av = MockAv::new(120.0, now);
    av.waiting = true;
    av.paused = false;
    av.rate = 0.0;
    av.next_frame = Some(0.0);
    step(&mut c, Event::Play);
    let _ = turn(&mut c, &mut av, now);
    assert_eq!(av.rate_calls, vec![1.0]);
    assert!(!av.recreate);

    now += STALL_NUDGE_DELAY;
    av.now = now;
    let _ = turn(&mut c, &mut av, now);
    assert_eq!(av.rate_calls, vec![1.0, 1.0], "local stall gets a nudge at 200 ms");
    assert!(!av.recreate);

    // Even if AVPlayer claims Playing + rate 1.0 while currentTime() stays 0.0, recreate fires.
    av.waiting = false;
    av.rate = 1.0;
    now += STALL_RECREATE_DELAY - STALL_NUDGE_DELAY;
    av.now = now;
    let _ = turn(&mut c, &mut av, now);
    assert!(av.recreate, "frozen local video must trigger in-place AVPlayer recreation");
    assert_eq!(c.state(), PlayerState::Playing);
}

fn step_pull(c: &mut Control, av: &mut MockAv, now: &mut Instant, dt_ms: u64, current: f64, item_time: f64) {
    *now += Duration::from_millis(dt_ms);
    av.now = *now;
    av.current = current;
    av.item_time = item_time;
    let _ = turn(c, av, *now);
}

#[test]
fn issue_4221_exact_seek_while_playing_holds_target_through_preroll_without_recreating() {
    let mut now = rune_core::time::now();
    let mut c = Control { kind: Kind::Video, ..Control::default() };
    let mut av = MockAv::new(120.0, now);
    av.meta.frame = Some(1.0 / 59.94);

    // Play to 0.93 s, then issue exact forward seek 0.93 -> 5.93 while playing (#4221 trace).
    step(&mut c, Event::Play);
    (av.paused, av.rate, av.next_frame) = (false, 1.0, Some(0.923));
    step_pull(&mut c, &mut av, &mut now, 0, 0.93, 0.93);
    step(&mut c, Event::Seek { to: 5.93, exact: true });
    step_pull(&mut c, &mut av, &mut now, 16, 0.93, 0.93);
    let (seq, rates_before) = (av.seek_seq, av.rate_calls.len());
    assert_eq!(av.seek_calls, vec![(5.93, true)]);

    // Seek completes at 5.93; timebase anchors ~2.54 s ahead so itemTimeForHostTime starts at 3.388.
    now += Duration::from_millis(90);
    av.now = now;
    assert_eq!(
        av.complete_seek(seq, true, 5.93),
        SeekDecision::Done { play_after: Some(1.0), floor: 5.93, drifted: false }
    );
    (av.paused, av.rate, av.next_frame) = (false, 1.0, Some(5.923));
    step_pull(&mut c, &mut av, &mut now, 40, 5.93, 3.388);
    assert_eq!(c.presented, Some(5.923));
    assert!((c.time - 5.93).abs() < 1e-6, "time() dipped to {}", c.time);
    assert!(!c.is_seeking());

    // Poll every 50 ms across the full 2.54 s preroll ramp (far past STALL_RECREATE_DELAY).
    let mut raw = 3.388;
    while raw + 0.05 < 5.93 {
        raw += 0.05;
        step_pull(&mut c, &mut av, &mut now, 50, 5.93, raw);
        assert!(!av.recreate, "must not recreate during active ramp at raw={raw:.3}");
        assert_eq!(av.seek_calls.len(), 1, "must never issue a backwards seek");
        assert_eq!(av.rate_calls.len(), rates_before + 1, "must not nudge while ramping");
        assert!((c.time - 5.93).abs() < 1e-6, "time() dipped during ramp at raw={raw:.3}: {}", c.time);
        assert_eq!(c.presented, Some(5.923));
    }

    // Once clocks catch up past 5.93, floor clears and playback advances smoothly.
    av.next_frame = Some(5.956);
    step_pull(&mut c, &mut av, &mut now, 50, 5.96, 5.97);
    assert!(av.playback_floor.is_none());
    assert!((c.time - 5.97).abs() < 1e-6);
    assert_eq!(c.presented, Some(5.956));
}

#[test]
fn issue_4221_negative_crossing_and_lagging_current_never_step_backwards() {
    let mut now = rune_core::time::now();
    // 1) Models [3.25..4.98] of #4221: target 1.641, raw ramps -0.86 across 0.0 -> 0.127 -> 0.916.
    let mut c = Control { kind: Kind::Video, ..Control::default() };
    let mut av = MockAv::new(120.0, now);
    step(&mut c, Event::Seek { to: 1.641, exact: true });
    step(&mut c, Event::Play);
    let _ = turn(&mut c, &mut av, now);
    let seq = av.seek_seq;
    let _ = av.complete_seek(seq, true, 1.641);
    (av.paused, av.rate, av.next_frame) = (false, 1.0, Some(1.635));
    for raw in [-0.86, -0.40, -0.03, 0.0, 0.127, 0.50, 0.916, 1.40, 1.60] {
        step_pull(&mut c, &mut av, &mut now, 120, 1.641, raw);
        assert!(!av.recreate, "negative-to-positive ramp must not recreate at raw={raw}");
        assert!((c.time - 1.641).abs() < 1e-6, "time() dropped at raw={raw}: {}", c.time);
    }
    step_pull(&mut c, &mut av, &mut now, 80, 1.68, 1.69);
    assert!((c.time - 1.69).abs() < 1e-6);

    // 2) Even if currentTime() ITSELF dips to 3.388 -> 3.715 while pres=5.923: backwards jump
    // never resets `recreates`, climbing never recreates, and freezing mid-ramp recreates at 5.93.
    let mut c2 = Control { kind: Kind::Video, ..Control::default() };
    let mut av2 = MockAv::new(120.0, now);
    av2.pending_recreates = 1;
    step(&mut c2, Event::Seek { to: 5.93, exact: true });
    step(&mut c2, Event::Play);
    let _ = turn(&mut c2, &mut av2, now);
    let seq2 = av2.seek_seq;
    let _ = av2.complete_seek(seq2, true, 5.93);
    (av2.paused, av2.rate, av2.next_frame) = (false, 1.0, Some(5.923));
    for cur in [3.388, 3.550, 3.715] {
        step_pull(&mut c2, &mut av2, &mut now, 160, cur, cur);
        assert!(!av2.recreate);
        assert_eq!(av2.stalls.recreates(), 1, "backwards drop must not reset recreate budget");
        assert!((c2.time - 5.93).abs() < 1e-6);
    }
    now += STALL_RECREATE_DELAY;
    av2.now = now;
    let _ = turn(&mut c2, &mut av2, now);
    assert!(av2.recreate);
    av2.apply_recreate(&mut c2);
    assert!((c2.time - 5.93).abs() < 1e-6, "recreate must preserve 5.93, got {}", c2.time);
    step_pull(&mut c2, &mut av2, &mut now, 16, 0.0, 0.0);
    assert_eq!(av2.seek_calls.last().copied(), Some((5.93, true)));
    assert_eq!(av2.stalls.recreates(), MAX_STALL_RECREATES);
}

#[test]
fn issue_4176_resume_handoff_negative_preroll_and_paused_kept_kick() {
    let mut now = rune_core::time::now();
    // 1) New Player: seek(3.40) -> 0.4 s dwell -> play() -> stall at lagging 0.90 recreates at 3.40.
    let mut c = Control { kind: Kind::Video, ..Control::default() };
    let mut av = MockAv::new(71.0, now);
    step(&mut c, Event::Seek { to: 3.40, exact: true });
    let _ = turn(&mut c, &mut av, now);
    step(&mut c, Event::Play);
    step_pull(&mut c, &mut av, &mut now, 400, 0.0, 0.0);
    let seq = av.seek_seq;
    let _ = av.complete_seek(seq, true, 3.40);
    (av.paused, av.rate, av.next_frame) = (false, 1.0, Some(3.40));
    step_pull(&mut c, &mut av, &mut now, 16, 3.40, 0.90);
    assert!((c.time - 3.40).abs() < 1e-6);
    now += STALL_RECREATE_DELAY;
    av.now = now;
    let _ = turn(&mut c, &mut av, now);
    assert!(av.recreate);
    av.apply_recreate(&mut c);
    assert!((c.time - 3.40).abs() < 1e-6);
    step_pull(&mut c, &mut av, &mut now, 16, 0.0, 0.0);
    assert_eq!(av.seek_calls, vec![(3.40, true), (3.40, true)]);

    // 2) First play at handoff from 0.0 with negative preroll (-0.90 -> 0.0 -> 0.05): no recreate.
    let mut c0 = Control { kind: Kind::Video, ..Control::default() };
    let mut av0 = MockAv::new(71.0, now);
    step(&mut c0, Event::Play);
    (av0.paused, av0.rate, av0.next_frame) = (false, 1.0, Some(0.0));
    step_pull(&mut c0, &mut av0, &mut now, 0, 0.0, -0.90);
    for i in 1..=9 {
        step_pull(&mut c0, &mut av0, &mut now, 100, 0.0, -0.90 + 0.10 * f64::from(i));
        assert!(!av0.recreate, "negative preroll countdown step {i} must not recreate");
    }
    step_pull(&mut c0, &mut av0, &mut now, 50, 0.05, 0.05);
    assert!((c0.time - 0.05).abs() < 1e-6);

    // 3) Kept paused player resumed at 3.40: installs resume floor, recreates at 3.40 if frozen.
    let mut ck = Control { kind: Kind::Video, ..Control::default() };
    let mut avk = MockAv::new(15.0, now);
    step(&mut ck, Event::Play);
    (avk.paused, avk.rate, avk.next_frame) = (false, 1.0, Some(3.40));
    step_pull(&mut ck, &mut avk, &mut now, 0, 3.40, 3.40);
    step(&mut ck, Event::Pause);
    step_pull(&mut ck, &mut avk, &mut now, 16, 3.40, 3.40);
    step(&mut ck, Event::Play);
    (avk.paused, avk.rate) = (false, 1.0);
    step_pull(&mut ck, &mut avk, &mut now, 16, 3.40, 0.90);
    assert!((ck.time - 3.40).abs() < 1e-6);
    now += STALL_RECREATE_DELAY;
    avk.now = now;
    let _ = turn(&mut ck, &mut avk, now);
    assert!(avk.recreate);
    avk.apply_recreate(&mut ck);
    assert!((ck.time - 3.40).abs() < 1e-6);
}

#[test]
fn floor_query_selection_backward_seek_early_unlock_and_preroll_cap() {
    assert!(should_use_current_for_query(None, Some(5.93), false));
    assert!(should_use_current_for_query(Some(-0.5), Some(1.64), false));
    assert!(!should_use_current_for_query(Some(3.30), Some(3.33), false));
    assert!(should_use_current_for_query(Some(3.388), Some(5.93), true));
    assert!(!should_use_current_for_query(Some(5.95), Some(5.93), true));

    // Drifted exact seek unlocks after 2 distinct forward-advancing decoded frames; accurate stays locked.
    let mut drifted = PlaybackFloor::new(5.93, true).unwrap();
    assert!(!drifted.note_frame(4.00) && !drifted.note_frame(4.00) && !drifted.note_frame(4.03));
    assert!(drifted.note_frame(4.07));
    let mut exact = PlaybackFloor::new(5.93, false).unwrap();
    assert!(!exact.note_frame(5.923) && !exact.clocks_caught_up(Some(5.92), Some(5.93)));
    assert!(exact.clocks_caught_up(Some(5.93), Some(5.93)));

    // Backward seek replaces old higher floor cleanly.
    let mut now = rune_core::time::now();
    let mut c = Control { kind: Kind::Video, ..Control::default() };
    let mut av = MockAv::new(60.0, now);
    step(&mut c, Event::Play);
    (av.paused, av.rate) = (false, 1.0);
    step_pull(&mut c, &mut av, &mut now, 0, 10.0, 10.0);
    step(&mut c, Event::Seek { to: 2.0, exact: true });
    step_pull(&mut c, &mut av, &mut now, 16, 10.0, 10.0);
    let seq = av.seek_seq;
    let _ = av.complete_seek(seq, true, 2.0);
    (av.paused, av.rate) = (false, 1.0);
    step_pull(&mut c, &mut av, &mut now, 16, 2.0, -0.5);
    assert!((c.time - 2.0).abs() < 1e-6);

    // MAX_PREROLL_GRACE bounds runaway negative clocks so recovery still fires.
    let (mut tracker, t0) = (StallTracker::default(), now);
    tracker.note_start(0.0, t0);
    for i in 0..40u64 {
        let a = tracker.observe(StallSample {
            is_local_video: true, desired_rate: 1.0, current: 0.0,
            raw_item_time: Some(-100.0 + i as f64 * 0.1), duration: 60.0,
            did_play_to_end: false, pip_active: false, now: t0 + Duration::from_millis(i * 100),
        });
        assert_eq!(a, StallAction::None);
    }
    let after = t0 + MAX_PREROLL_GRACE + STALL_RECREATE_DELAY + Duration::from_millis(100);
    assert_eq!(
        tracker.observe(StallSample {
            is_local_video: true, desired_rate: 1.0, current: 0.0, raw_item_time: Some(-90.0),
            duration: 60.0, did_play_to_end: false, pip_active: false, now: after,
        }),
        StallAction::Recreate
    );
}

#[test]
fn is_av_buffering_tracks_loading_waiting_and_failure() {
    // Still loading (`Unknown`) reports buffering whether or not AVPlayer is already waiting.
    assert!(is_av_buffering(false, false, false, false));
    assert!(is_av_buffering(false, false, false, true));
    // Ready item buffers iff `AVPlayerTimeControlStatus::WaitingToPlayAtSpecifiedRate`.
    assert!(is_av_buffering(true, false, false, true));
    assert!(!is_av_buffering(true, false, false, false));
    // Primary item or active looper replica failure never reports buffering.
    assert!(!is_av_buffering(false, true, false, true));
    assert!(!is_av_buffering(true, true, false, true));
    assert!(!is_av_buffering(true, false, true, true));
}
