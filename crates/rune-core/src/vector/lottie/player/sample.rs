//! Advance the playback clock, schedule the next sample, and update shapes.

use rune_motion::{AnimLoop, AnimPlayback};

use crate::live::{Live, LiveShape};
use crate::shape::Shape;
use crate::vector::scene::VectorFit;
use crate::vector::track::TrackActivity;

use super::{EPS, LottiePlayer, LottieStep};

impl LottiePlayer {
    /// Advances playback to runtime timestamp `now` (seconds) under `reduced_motion` and
    /// `visible` gates.
    pub fn step(&mut self, now: f64, reduced_motion: bool, visible: bool) -> LottieStep {
        self.step_inner(None, now, reduced_motion, visible)
    }

    /// Advances playback by overriding the sample position from a [`Live<f32>`] normalized
    /// progress handle (`0.0..=1.0`), honored even under reduced motion.
    pub fn step_with_progress(
        &mut self,
        progress: &Live<f32>,
        now: f64,
        reduced_motion: bool,
        visible: bool,
    ) -> LottieStep {
        self.step_inner(Some(progress.get()), now, reduced_motion, visible)
    }

    fn step_inner(
        &mut self,
        live_progress: Option<f32>,
        now: f64,
        reduced_motion: bool,
        visible: bool,
    ) -> LottieStep {
        let now = if now.is_finite() { now } else { self.last_wall_t };
        self.last_wall_t = now;
        let (win_start, win_end) = self.active_window();
        let win_dur = (win_end - win_start).max(0.0);

        if !visible {
            let (sample_t, hold_end) = self.last_sampled.unwrap_or((win_start, false));
            return self.make_step(sample_t, hold_end, false, false, false, 0.0, None);
        }

        // Explicit Live<f32> scrub always takes precedence, even under reduced motion.
        if let Some(raw_p) = live_progress {
            let p = if raw_p.is_finite() { raw_p.clamp(0.0, 1.0) as f64 } else { 0.0 };
            let sample_t = win_start + win_dur * p;
            let hold_end = p >= 1.0 && win_dur > 0.0;
            let changed = self.record_sample(sample_t, hold_end, now);
            return self.make_step(sample_t, hold_end, false, changed, false, 0.0, None);
        }

        // Reduced motion holds the configured static frame (default frame 0) with zero wakeups
        // unless the app explicitly seeked to another frame while paused.
        if reduced_motion && !self.explicit_seek_active && self.pending_seek.is_none() {
            let rm_t = self.animation.frame_to_secs(self.reduced_motion_frame);
            let rm_hold = self.reduced_motion_frame >= self.animation.out_frame()
                && self.animation.duration_secs() > 0.0;
            self.was_advancing = false;
            let changed = self.record_sample(rm_t, rm_hold, now);
            return self.make_step(rm_t, rm_hold, false, changed, false, 0.0, None);
        }

        if let Some(seek_local) = self.pending_seek.take() {
            let seek_pb = AnimPlayback::seconds(seek_local as f32);
            let _anchored = self.clock.advance(seek_pb, win_dur, false, now, false);
            if !self.playing || reduced_motion {
                let sample_t = win_start + seek_local;
                let hold_end = seek_local >= win_dur - EPS && win_dur > 0.0;
                self.last_playback = seek_pb;
                let changed = self.record_sample(sample_t, hold_end, now);
                return self.make_step(sample_t, hold_end, false, changed, false, 0.0, None);
            }
        }

        if self.animation.scene().is_static() || win_dur <= EPS {
            let sample_t = win_start;
            let changed = self.record_sample(sample_t, false, now);
            let just_completed = if self.playing && self.loop_mode == AnimLoop::Once && !self.completed {
                self.completed = true;
                true
            } else {
                false
            };
            return self.make_step(sample_t, false, false, changed, just_completed, 0.0, None);
        }

        let playback = self.active_playback();
        let raw = self.clock.advance(playback, win_dur, false, now, reduced_motion);

        // Enforce capped sampling cadence while actively advancing with unchanged playback.
        if let Some(step_secs) = self.rate.step_secs()
            && raw.advancing
            && playback == self.last_playback
            && let Some((prev_t, prev_hold)) = self.last_sampled
            && let Some(prev_wall) = self.last_sample_wall_t
            && now >= prev_wall
            && (now - prev_wall) + EPS < step_secs
        {
            let rate_wake = prev_wall + step_secs;
            let hold_wake =
                self.compute_hold_wake(prev_t, raw.velocity, win_start, win_end, now);
            let next_wake_at = hold_wake.map(|hw| hw.max(rate_wake));
            let advancing = next_wake_at.is_some();
            return self.make_step(
                prev_t,
                prev_hold,
                advancing,
                false,
                false,
                if advancing { raw.velocity } else { 0.0 },
                next_wake_at,
            );
        }

        let sample_t = (win_start + raw.sample_t).clamp(win_start, win_end);
        let changed = self.record_sample(sample_t, raw.hold_end, now);
        self.last_playback = playback;

        let mut just_completed = false;
        if self.playing && self.loop_mode == AnimLoop::Once && self.speed != 0.0 && !reduced_motion {
            let at_end = if self.speed > 0.0 {
                raw.hold_end || raw.sample_t >= win_dur - EPS
            } else {
                raw.sample_t <= EPS
            };
            if raw.advancing {
                self.was_advancing = true;
                self.completed = false;
            } else if at_end && (self.was_advancing || !self.completed) {
                self.was_advancing = false;
                if !self.completed {
                    self.completed = true;
                    just_completed = true;
                }
            }
        } else {
            self.was_advancing = raw.advancing;
        }

        let next_wake_at = if !raw.advancing || raw.velocity == 0.0 {
            None
        } else {
            let hold_wake =
                self.compute_hold_wake(sample_t, raw.velocity, win_start, win_end, now);
            match (hold_wake, self.rate.step_secs()) {
                (Some(hw), Some(step_secs)) => Some(hw.max(now + step_secs)),
                (hw, None) => hw,
                (None, Some(_)) => None,
            }
        };
        let advancing = next_wake_at.is_some();

        self.make_step(
            sample_t,
            raw.hold_end,
            advancing,
            changed,
            just_completed,
            if advancing { raw.velocity } else { 0.0 },
            next_wake_at,
        )
    }

    fn record_sample(&mut self, sample_t: f64, hold_end: bool, now: f64) -> bool {
        let changed = match self.last_sampled {
            None => true,
            Some((prev_t, prev_hold)) => (sample_t - prev_t).abs() > EPS || hold_end != prev_hold,
        };
        if changed {
            self.rev = self.rev.wrapping_add(1);
        }
        self.last_sampled = Some((sample_t, hold_end));
        self.last_sample_wall_t = Some(now);
        changed
    }

    #[allow(clippy::too_many_arguments)]
    fn make_step(
        &self,
        sample_t: f64,
        hold_end: bool,
        advancing: bool,
        changed: bool,
        completed: bool,
        velocity: f64,
        next_wake_at: Option<f64>,
    ) -> LottieStep {
        let (win_start, win_end) = self.active_window();
        let dur = (win_end - win_start).max(0.0);
        let progress = if dur <= EPS {
            0.0
        } else {
            ((sample_t - win_start) / dur).clamp(0.0, 1.0) as f32
        };
        LottieStep {
            sample_t,
            frame: self.animation.secs_to_frame(sample_t),
            progress,
            hold_end,
            advancing,
            changed,
            completed,
            velocity,
            next_wake_at,
        }
    }

    fn compute_hold_wake(
        &self,
        sample_t: f64,
        velocity: f64,
        win_start: f64,
        win_end: f64,
        now: f64,
    ) -> Option<f64> {
        let speed = velocity.abs();
        if !speed.is_finite() || speed <= EPS {
            return None;
        }
        let forward = velocity > 0.0;
        match self.animation.scene().activity_at(sample_t, forward) {
            TrackActivity::Changing => Some(now),
            TrackActivity::HoldUntil(target) => {
                let clamped = target.clamp(win_start, win_end);
                let delta = if forward {
                    (clamped - sample_t).max(0.0)
                } else {
                    (sample_t - clamped).max(0.0)
                };
                Some(now + delta / speed)
            }
            TrackActivity::Static => match self.loop_mode {
                AnimLoop::Once => {
                    // Wake right at the window boundary so completion fires accurately.
                    let delta = if forward {
                        (win_end - sample_t).max(0.0)
                    } else {
                        (sample_t - win_start).max(0.0)
                    };
                    if delta <= EPS { None } else { Some(now + delta / speed) }
                }
                AnimLoop::Loop | AnimLoop::PingPong => {
                    if win_end - win_start <= EPS {
                        return None;
                    }
                    let delta = if forward {
                        (win_end - sample_t).max(0.0)
                    } else {
                        (sample_t - win_start).max(0.0)
                    };
                    Some(now + delta / speed)
                }
            },
        }
    }

    /// Samples the animation at the player's current position into a freshly allocated [`Shape`].
    pub fn sample_shape(&self) -> Shape {
        let mut out = Shape::with_capacity(self.animation.scene().nodes().len());
        self.sample_into(&mut out);
        out
    }

    /// Clears `out` (reusing capacity) and samples at the player's current position.
    pub fn sample_into(&self, out: &mut Shape) {
        let (t, hold_end) = self.current_sample_state();
        self.animation.scene().sample_into_at(t, hold_end, out);
    }

    /// Samples at the player's current position fitted into `viewport`.
    pub fn sample_shape_in(&self, viewport: [f32; 2], fit: VectorFit) -> Shape {
        let mut out = Shape::with_capacity(self.animation.scene().nodes().len());
        self.sample_into_in(viewport, fit, &mut out);
        out
    }

    /// Clears `out` and samples at the player's current position fitted into `viewport`.
    pub fn sample_into_in(&self, viewport: [f32; 2], fit: VectorFit, out: &mut Shape) {
        let (t, hold_end) = self.current_sample_state();
        self.animation.scene().sample_into_in(viewport, t, hold_end, fit, out);
    }

    /// Evaluates the current frame into a capacity-recycled [`LiveShape`] without holding locks
    /// during evaluation.
    pub fn sync_live_shape(&self, live: &LiveShape) -> bool {
        let (t, hold_end) = self.current_sample_state();
        let scene = self.animation.scene();
        live.update(|mut buf| {
            scene.sample_into_at(t, hold_end, &mut buf);
            buf
        })
    }

    /// Evaluates the current frame fitted into `viewport` into `live`.
    pub fn sync_live_shape_in(
        &self,
        live: &LiveShape,
        viewport: [f32; 2],
        fit: VectorFit,
    ) -> bool {
        let (t, hold_end) = self.current_sample_state();
        let scene = self.animation.scene();
        live.update(|mut buf| {
            scene.sample_into_in(viewport, t, hold_end, fit, &mut buf);
            buf
        })
    }

    /// Convenience helper calling [`Self::step`] and syncing `live` only when `step.changed`.
    pub fn step_and_sync(
        &mut self,
        now: f64,
        reduced_motion: bool,
        visible: bool,
        live: &LiveShape,
    ) -> LottieStep {
        let step = self.step(now, reduced_motion, visible);
        if step.changed {
            self.sync_live_shape(live);
        }
        step
    }
}
