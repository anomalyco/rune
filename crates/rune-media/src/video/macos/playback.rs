//! Pure-Rust playback-state classification for macOS `AVPlayer`.
//!
//! Separated from Objective-C bindings so end-of-item detection, stall handling, and retry
//! throttling are verified deterministically across all platforms.

use rune_core::time::Instant;
use std::time::Duration;

/// Minimum interval between re-applying `setRate` when `AVPlayer` unexpectedly drops back to
/// `Paused` (`rate == 0`) before reaching the end of its item.
pub(in crate::video) const RESUME_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// Maximum clip length (seconds) for which an `AVPlayerItemDidPlayToEndTimeNotification` with
/// `current == 0.0` is accepted as a genuine end rather than a stale notification arriving right
/// after a loop restart seek back to zero.
const SHORT_CLIP_END_SECS: f64 = 0.1;

/// How an `AVPlayer` snapshot is interpreted while the state machine expects a positive rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::video) enum PlaybackCheck {
    /// Advancing normally, or buffering (`AVPlayerTimeControlStatusWaitingToPlayAtSpecifiedRate`).
    Running,
    /// Reached the end of the item (`AVPlayerItemDidPlayToEndTimeNotification` or paused at end).
    Ended,
    /// `AVPlayer` dropped to `Paused` (`rate == 0`) before reaching the end of the item; re-apply
    /// the desired rate without seeking back to zero.
    Resume,
}

/// Classifies an `AVPlayer` snapshot while the clip's stage expects playback to be running.
pub(in crate::video) fn classify_playback(
    waiting: bool,
    paused: bool,
    rate: f32,
    did_play_to_end: bool,
    current: f64,
    duration: f64,
) -> PlaybackCheck {
    if waiting {
        return PlaybackCheck::Running;
    }
    if !paused || rate != 0.0 {
        return PlaybackCheck::Running;
    }
    let valid_end_notice = did_play_to_end
        && (current > 0.0 || (duration.is_finite() && duration >= 0.0 && duration <= SHORT_CLIP_END_SECS));
    if valid_end_notice || near_clip_end(current, duration) {
        PlaybackCheck::Ended
    } else {
        PlaybackCheck::Resume
    }
}

/// Whether `current` sits close enough to a positive `duration` that a `Paused` (`rate == 0`)
/// player without an end notification yet counts as having reached the end rather than stalling
/// at startup or mid-clip. Always `false` at `current <= 0.0`.
pub(in crate::video) fn near_clip_end(current: f64, duration: f64) -> bool {
    if !current.is_finite() || !duration.is_finite() || duration <= 0.0 || current <= 0.0 {
        return false;
    }
    let threshold = (duration - 0.1).max(duration * 0.9);
    current >= threshold
}

/// Whether enough time has elapsed since `last_resume` to re-issue `setRate`.
pub(in crate::video) fn resume_due(last_resume: Option<Instant>, now: Instant) -> bool {
    last_resume.is_none_or(|prev| now.saturating_duration_since(prev) >= RESUME_RETRY_INTERVAL)
}

#[cfg(test)]
mod tests {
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

    /// Scripted `Port` mirroring `macos::port::Av`'s `stopped()` behavior for two-player tests.
    struct MockAv {
        meta: Meta,
        now: Instant,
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
        restarts: usize,
        rate_calls: Vec<f32>,
        pushed_pts: Vec<f64>,
    }

    impl MockAv {
        fn new(duration: f64, now: Instant) -> Self {
            Self {
                meta: Meta { duration, size: Some((1194, 720)), frame: Some(1.0 / 29.97), sound: true },
                now,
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
                restarts: 0,
                rate_calls: Vec::new(),
                pushed_pts: Vec::new(),
            }
        }
    }

    impl Port for MockAv {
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
        fn item(&self) -> Item { Item::Ready }
        fn orient(&mut self) {}
        fn item_facts(&self) -> Meta { self.meta }
        fn alive(&self) -> bool { self.alive }
        fn set_muted(&mut self, _: bool) {}
        fn set_volume(&mut self, _: f32) {}
        fn set_output_device(&mut self, _: Option<&str>) {}
        fn seek_to(&mut self, at: f64, _: bool) {
            self.ended = false;
            self.current = at;
            self.item_time = at;
            self.next_frame = Some(at);
        }
        fn snap_for_step(&mut self, _: Attempt, _: i32) -> bool { false }
        fn step_by(&mut self, _: i32) -> bool { false }
        fn set_rate(&mut self, rate: f32) {
            self.desired_rate = rate.max(0.0);
            self.last_resume = (rate > 0.0).then_some(self.now);
            if rate > 0.0 {
                self.ended = false;
            } else {
                self.paused = true;
                self.rate = 0.0;
            }
            self.rate_calls.push(rate);
        }
        fn restart(&mut self, rate: f32) {
            self.restarts += 1;
            self.ended = false;
            self.desired_rate = rate.max(0.0);
            self.last_resume = (rate > 0.0).then_some(self.now);
            self.current = 0.0;
            self.item_time = 0.0;
            // Seeking back to 0 causes AVPlayerItemVideoOutput to re-emit frame 0.
            self.next_frame = Some(0.0);
        }
        fn frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> (f64, Result<Option<f64>, String>) {
            let landed = self.next_frame.take().map(|pts| {
                let _id = next_id();
                self.pushed_pts.push(pts);
                pts
            });
            (self.item_time, Ok(landed))
        }
        fn current(&self) -> f64 { self.current }
        fn stopped(&mut self) -> bool {
            match classify_playback(
                self.waiting,
                self.paused,
                self.rate,
                self.ended,
                self.current,
                self.meta.duration,
            ) {
                PlaybackCheck::Running => {
                    if self.ended && !self.waiting && !self.paused && self.rate > 0.0 {
                        self.ended = false;
                    }
                    false
                }
                PlaybackCheck::Ended => true,
                PlaybackCheck::Resume => {
                    if self.ended {
                        self.ended = false;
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
        // WaitingToPlayAtSpecifiedRate, then actually advancing after a throttled setRate retry.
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

        // Once RESUME_RETRY_INTERVAL elapses while still Paused + rate 0, setRate(1.0) is re-issued
        // without seeking back to 0.
        now += RESUME_RETRY_INTERVAL;
        av2.now = now;
        let _ = turn(&mut c2, &mut av2, now);
        assert_eq!(av2.restarts, 0);
        assert_eq!(av2.rate_calls, vec![1.0, 1.0]);

        // Transitions to WaitingToPlayAtSpecifiedRate: still Running, no extra retry or Restart.
        av2.paused = false;
        av2.waiting = true;
        now += RESUME_RETRY_INTERVAL;
        av2.now = now;
        let _ = turn(&mut c2, &mut av2, now);
        assert_eq!(av2.restarts, 0);
        assert_eq!(av2.rate_calls, vec![1.0, 1.0]);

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

}
