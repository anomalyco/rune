use super::*;
use crate::video::phases::{Event, Item, SEEK_PATIENCE, step};
use crate::video::turn::{Port, Turn, sync_buffering, turn};
use crate::video::{Control, Kind, Meta, PlayerState, WAKE_MIN, WakerSlot};
use rune_core::machine::Attempt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct RemotePort {
    now: Instant,
    is_local: bool,
    alive: bool,
    item: Item,
    meta: Meta,
    current: f64,
    desired_rate: f32,
    waiting_to_play: bool,
    buffer_empty: bool,
    stopped: bool,
    seek_seq: u64,
    pending_seek: Option<PendingSeek>,
    next_frame: Option<f64>,
    rates: Vec<f32>,
}

impl RemotePort {
    fn new(now: Instant, is_local: bool) -> Self {
        Self {
            now,
            is_local,
            alive: false,
            item: Item::Ready,
            meta: Meta {
                duration: 40.0,
                size: Some((640, 360)),
                frame: Some(1.0 / 30.0),
                sound: false,
            },
            current: 0.0,
            desired_rate: 0.0,
            waiting_to_play: false,
            buffer_empty: false,
            stopped: false,
            seek_seq: 0,
            pending_seek: None,
            next_frame: None,
            rates: Vec::new(),
        }
    }

    fn complete_seek(&mut self, seq: u64, finished: bool, landed_current: f64) -> SeekDecision {
        self.current = landed_current;
        let decision = resolve_seek_done(
            &mut self.pending_seek,
            seq,
            finished,
            landed_current,
            self.meta.duration,
            self.meta.frame,
            self.now,
        );
        if let SeekDecision::Done { play_after: Some(rate), .. } = decision
            && self.desired_rate > 0.0
        {
            self.rates.push(rate);
        }
        decision
    }

    fn expire_if_due(&mut self) {
        if let Some(expired) = expire_pending_seek(&mut self.pending_seek, self.is_local, self.now)
            && let Some(rate) = expired.play_after
            && self.desired_rate > 0.0
        {
            self.rates.push(rate);
        }
    }
}

impl Port for RemotePort {
    fn on_main(&mut self) -> bool {
        true
    }
    fn take_poster(&mut self) -> Option<(Attempt, Result<Meta, String>)> {
        None
    }
    fn show_poster(&mut self, _: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String> {
        Ok(None)
    }
    fn ask_poster(&mut self, _: f64, _: Attempt) {}
    fn make_player(&mut self) -> Result<Instant, String> {
        self.alive = true;
        Ok(self.now)
    }
    fn drop_player(&mut self) {
        self.alive = false;
    }
    fn unpark(&mut self) {}
    fn item(&self) -> Item {
        self.item.clone()
    }
    fn orient(&mut self) {}
    fn item_facts(&self) -> Meta {
        self.meta
    }
    fn alive(&self) -> bool {
        self.alive
    }
    fn set_muted(&mut self, _: bool) {}
    fn set_volume(&mut self, _: f32) {}
    fn set_output_device(&mut self, _: Option<&str>) {}
    fn seek_to(&mut self, at: f64, exact: bool) {
        self.seek_seq = self.seek_seq.wrapping_add(1);
        let seq = self.seek_seq;
        let play_after = (self.desired_rate > 0.0).then_some(self.desired_rate);
        self.pending_seek = Some(PendingSeek {
            seq,
            target: at,
            exact,
            started: self.now,
            play_after,
            retries: 0,
        });
    }
    fn snap_for_step(&mut self, _: Attempt, _: i32) -> bool {
        false
    }
    fn step_by(&mut self, _: i32) -> bool {
        false
    }
    fn set_rate(&mut self, rate: f32) {
        self.desired_rate = rate.max(0.0);
        if self.desired_rate > 0.0 {
            if let Some(pending) = self.pending_seek.as_mut() {
                pending.play_after = Some(self.desired_rate);
                return;
            }
            self.rates.push(self.desired_rate);
        } else if let Some(pending) = self.pending_seek.as_mut() {
            pending.play_after = None;
        }
    }
    fn restart(&mut self, rate: f32) {
        self.desired_rate = rate.max(0.0);
        self.seek_to(0.0, true);
    }
    fn frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> (f64, Result<Option<f64>, String>) {
        self.expire_if_due();
        if let Some(pending) = self.pending_seek {
            return (pending.target, Ok(None));
        }
        let landed = self.next_frame.take().inspect(|_| {
            let _ = next_id();
        });
        (self.current, Ok(landed))
    }
    fn current(&self) -> f64 {
        self.current
    }
    fn stopped(&mut self) -> bool {
        self.expire_if_due();
        self.pending_seek.is_none() && self.stopped
    }
    fn hold_seek(&self) -> bool {
        should_hold_seek(
            self.is_local,
            self.pending_seek.is_some(),
            self.buffer_empty,
            self.waiting_to_play,
        )
    }
    fn buffering(&self) -> bool {
        if !self.alive || matches!(self.item, Item::Failed(_)) {
            return false;
        }
        classify_buffering(
            self.item == Item::Loading,
            self.waiting_to_play,
            self.is_local,
            self.pending_seek.is_some(),
            self.buffer_empty,
        )
    }
}

fn ready_video_at(t0: Instant, is_local: bool, shown: f64) -> (Control, RemotePort) {
    let mut c = Control::default();
    let mut port = RemotePort::new(t0, is_local);
    port.current = shown;
    port.next_frame = Some(shown);
    step(&mut c, Event::Play);
    assert_eq!(turn(&mut c, &mut port, t0), Turn::Finished);
    assert_eq!(c.presented, Some(shown));
    assert!(!c.is_seeking());
    (c, port)
}

#[test]
fn expire_pending_seek_only_times_out_local_clips() {
    let t0 = rune_core::time::now();
    let make = || {
        Some(PendingSeek {
            seq: 1,
            target: 35.3,
            exact: true,
            started: t0,
            play_after: Some(1.0),
            retries: 0,
        })
    };

    let mut remote = make();
    assert_eq!(expire_pending_seek(&mut remote, false, t0 + SEEK_SETTLE_TIMEOUT), None);
    assert_eq!(expire_pending_seek(&mut remote, false, t0 + Duration::from_secs(60)), None);
    assert!(remote.is_some(), "remote pending seek must stay alive while bytes are missing");

    let mut local = make();
    assert_eq!(
        expire_pending_seek(&mut local, true, t0 + SEEK_SETTLE_TIMEOUT),
        Some(ExpiredSeek { play_after: Some(1.0), floor: 35.3, exact: true }),
    );
    assert!(local.is_none());
}

#[test]
fn remote_seek_stays_seeking_past_timeout_while_playing_and_after_early_completion() {
    let t0 = rune_core::time::now();
    let (mut c, mut port) = ready_video_at(t0, false, 1.0);

    step(&mut c, Event::Seek { to: 35.3, exact: true });
    port.buffer_empty = true;
    turn(&mut c, &mut port, t0);
    let seq = port.seek_seq;
    assert!(c.is_seeking());
    assert!((c.time - 35.3).abs() < 1e-6);

    // 1. Completion handler is still late 10 s later: stays seeking, holds target time, and
    //    never starts playback prematurely.
    let rates_before = port.rates.len();
    let t1 = t0 + Duration::from_secs(10);
    port.now = t1;
    turn(&mut c, &mut port, t1);
    assert!(c.is_seeking());
    assert!(port.pending_seek.is_some());
    assert_eq!(port.rates.len(), rates_before);
    assert!((c.time - 35.3).abs() < 1e-6);
    assert_eq!(c.presented, Some(1.0));
    assert!(c.buffering, "playing remote seek with empty buffer reports buffering");

    // 2. AVPlayer calls completion early before target bytes arrive (buffer still empty).
    port.complete_seek(seq, true, 35.3);
    port.waiting_to_play = true;
    let t2 = t0 + Duration::from_secs(20);
    port.now = t2;
    turn(&mut c, &mut port, t2);
    assert!(c.is_seeking(), "empty buffer and waiting keep remote seek active");
    assert!((c.time - 35.3).abs() < 1e-6);
    assert_eq!(c.presented, Some(1.0));

    // 3. Bytes arrive at 20.1 s, one pull before the decoder emits the frame: the refreshed
    //    SEEK_PATIENCE window prevents expiring on the very frame bytes show up.
    port.buffer_empty = false;
    port.waiting_to_play = false;
    let t3 = t0 + Duration::from_millis(20_100);
    port.now = t3;
    turn(&mut c, &mut port, t3);
    assert!(c.is_seeking(), "decoder gets a fresh SEEK_PATIENCE window once bytes arrive");
    assert!((c.time - 35.3).abs() < 1e-6);

    // 4. Target frame lands: is_seeking clears and presented updates.
    port.next_frame = Some(35.3);
    let t4 = t0 + Duration::from_millis(20_150);
    port.now = t4;
    turn(&mut c, &mut port, t4);
    assert!(!c.is_seeking());
    assert_eq!(c.presented, Some(35.3));
    assert!(!c.buffering);
}

#[test]
fn remote_paused_seek_stays_seeking_throttles_due_and_clears_on_failure() {
    let t0 = rune_core::time::now();
    let (mut c, mut port) = ready_video_at(t0, false, 1.0);
    step(&mut c, Event::Pause);
    turn(&mut c, &mut port, t0);

    step(&mut c, Event::Seek { to: 35.3, exact: true });
    port.buffer_empty = true;
    turn(&mut c, &mut port, t0);
    let seq = port.seek_seq;

    assert!(PAUSED_SEEK_POLL.as_secs_f64() > WAKE_MIN);
    assert_eq!(
        paused_seek_due(false, port.pending_seek.is_some(), port.buffer_empty, t0),
        Some(t0 + PAUSED_SEEK_POLL),
    );

    // Still waiting 15 s later while paused.
    let t1 = t0 + Duration::from_secs(15);
    port.now = t1;
    turn(&mut c, &mut port, t1);
    assert!(c.is_seeking());
    assert!(!c.buffering, "paused clip never reports buffering");
    assert!((c.time - 35.3).abs() < 1e-6);

    // Early completion while paused with empty buffer stays seeking and stays throttled.
    port.complete_seek(seq, true, 35.3);
    let t2 = t0 + Duration::from_secs(25);
    port.now = t2;
    turn(&mut c, &mut port, t2);
    assert!(c.is_seeking());
    assert_eq!(
        paused_seek_due(false, false, true, port.now),
        Some(port.now + PAUSED_SEEK_POLL),
    );
    // Once bytes are buffered and the completion handler ran, poll every refresh for the frame.
    assert_eq!(paused_seek_due(false, false, false, port.now), None);
    assert_eq!(paused_seek_due(true, false, true, port.now), None);
    assert_eq!(paused_seek_due(true, true, false, port.now), Some(port.now + PAUSED_SEEK_POLL));

    // Item failure ends the seek cleanly.
    port.item = Item::Failed("network lost".into());
    let t3 = t0 + Duration::from_secs(26);
    port.now = t3;
    assert_eq!(turn(&mut c, &mut port, t3), Turn::Idle);
    assert!(!c.is_seeking());
    assert!(!c.buffering);
    assert!(c.failed());
}

#[test]
fn new_seek_replaces_waiting_remote_seek_and_local_keeps_timeout() {
    let t0 = rune_core::time::now();
    let (mut c, mut port) = ready_video_at(t0, false, 1.0);

    step(&mut c, Event::Seek { to: 35.3, exact: true });
    port.buffer_empty = true;
    turn(&mut c, &mut port, t0);
    let old_seq = port.seek_seq;

    // Replace with a seek into an already-buffered region.
    let t1 = t0 + Duration::from_secs(5);
    port.now = t1;
    step(&mut c, Event::Seek { to: 10.0, exact: true });
    turn(&mut c, &mut port, t1);
    let new_seq = port.seek_seq;
    assert_ne!(old_seq, new_seq);
    assert!((c.time - 10.0).abs() < 1e-6);

    // Late completion for the superseded seek is ignored.
    assert_eq!(port.complete_seek(old_seq, false, 1.0), SeekDecision::Ignore);
    assert!(c.is_seeking());

    // New seek completes and delivers its frame.
    port.buffer_empty = false;
    assert!(matches!(port.complete_seek(new_seq, true, 10.0), SeekDecision::Done { .. }));
    port.next_frame = Some(10.0);
    turn(&mut c, &mut port, t1);
    assert!(!c.is_seeking());
    assert_eq!(c.presented, Some(10.0));

    // Local clip still expires after SEEK_PATIENCE / SEEK_SETTLE_TIMEOUT.
    let (mut lc, mut lport) = ready_video_at(t0, true, 1.0);
    step(&mut lc, Event::Seek { to: 20.0, exact: true });
    lport.buffer_empty = true;
    turn(&mut lc, &mut lport, t0);
    assert!(lc.is_seeking());

    let lt1 = t0 + SEEK_PATIENCE + Duration::from_millis(1);
    lport.now = lt1;
    turn(&mut lc, &mut lport, lt1);
    assert!(!lc.is_seeking(), "local clip must keep SEEK_PATIENCE timeout");
    assert!(lport.pending_seek.is_none(), "local clip must keep SEEK_SETTLE_TIMEOUT");
}

#[test]
fn buffering_tracks_loading_waiting_resume_pause_step_end_and_failure() {
    let t0 = rune_core::time::now();
    let mut c = Control::default();
    let mut port = RemotePort::new(t0, false);
    port.item = Item::Loading;

    let waker_slot = WakerSlot::default();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_ref = Arc::clone(&wakes);
    waker_slot.set(Arc::new(move || {
        wakes_ref.fetch_add(1, Ordering::SeqCst);
    }));

    // Loading while playing sets buffering and bumps generation once.
    step(&mut c, Event::Play);
    assert_eq!(turn(&mut c, &mut port, t0), Turn::Finished);
    assert!(c.buffering);
    let g1 = c.generation;
    waker_slot.tell(g1);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Still loading on next pull does not spam generation.
    turn(&mut c, &mut port, t0 + Duration::from_millis(16));
    assert!(c.buffering);
    assert_eq!(c.generation, g1);

    // Item becomes ready and plays normally: buffering clears.
    port.item = Item::Ready;
    port.current = 3.0;
    port.next_frame = Some(3.0);
    turn(&mut c, &mut port, t0 + Duration::from_millis(32));
    assert_eq!(c.state(), PlayerState::Playing);
    assert!(!c.buffering);
    let g2 = c.generation;
    assert!(g2 > g1);
    waker_slot.tell(g2);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    // Stalls in WaitingToPlayAtSpecifiedRate: state stays Playing, buffering flips true once.
    port.waiting_to_play = true;
    turn(&mut c, &mut port, t0 + Duration::from_secs(1));
    assert_eq!(c.state(), PlayerState::Playing);
    assert!(c.buffering);
    let g3 = c.generation;
    assert_eq!(g3, g2 + 1);
    waker_slot.tell(g3);
    assert_eq!(wakes.load(Ordering::SeqCst), 3);

    turn(&mut c, &mut port, t0 + Duration::from_secs(2));
    assert_eq!(c.generation, g3);

    // Resumes playing: buffering flips false and bumps generation once.
    port.waiting_to_play = false;
    turn(&mut c, &mut port, t0 + Duration::from_secs(3));
    assert!(!c.buffering);
    assert_eq!(c.generation, g3 + 1);

    // Pause clears buffering and bumps generation even if native still reports waiting.
    port.waiting_to_play = true;
    sync_buffering(&mut c, &port);
    assert!(c.buffering);
    let g_buf = c.generation;
    step(&mut c, Event::Pause);
    sync_buffering(&mut c, &port);
    assert!(!c.buffering);
    assert_eq!(c.generation, g_buf + 1);

    // Step also clears buffering and bumps generation.
    step(&mut c, Event::Play);
    sync_buffering(&mut c, &port);
    assert!(c.buffering);
    let g_step = c.generation;
    step(&mut c, Event::Step(1));
    assert!(!c.buffering);
    assert_eq!(c.generation, g_step + 1);

    // Reaching clip end clears buffering.
    step(&mut c, Event::Play);
    turn(&mut c, &mut port, t0 + Duration::from_secs(4));
    assert!(c.buffering);
    port.waiting_to_play = false;
    port.current = 40.0;
    port.stopped = true;
    turn(&mut c, &mut port, t0 + Duration::from_secs(5));
    assert_eq!(c.state(), PlayerState::Ended);
    assert!(!c.buffering);

    // Audio still loading returns Turn::Loading and also reports buffering while playing.
    let mut ac = Control { kind: Kind::Audio, ..Control::default() };
    let mut aport = RemotePort::new(t0, false);
    aport.meta = Meta { duration: 40.0, size: None, frame: None, sound: true };
    aport.item = Item::Loading;
    ac.open(Ok(aport.meta));
    step(&mut ac, Event::Play);
    assert_eq!(turn(&mut ac, &mut aport, t0), Turn::Loading);
    assert!(ac.buffering);
    assert_eq!(ac.state(), PlayerState::Playing);
}
