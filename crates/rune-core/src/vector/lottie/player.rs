//! Stateful playback driver ([`LottiePlayer`]) and thread-safe element handle
//! ([`LottieControl`]) for [`LottieAnimation`] built on [`VectorScene`] and `rune-motion`.

use std::sync::Arc;

use rune_motion::{AnimLoop, AnimPlayback, AnimRate, PlaybackClock};

use crate::live::{Live, LiveShape};
use crate::shape::Shape;

use super::limits::LottieAnimation;
use super::super::player::VectorPlayer;
use super::super::scene::{VectorFit, VectorScene};
use super::super::track::TrackActivity;

const EPS: f64 = 1e-9;

/// Result of advancing a [`LottiePlayer`] or [`LottieControl`] to a runtime timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LottieStep {
    /// Active clip timestamp in scene seconds (`0.0..=duration_secs`).
    pub sample_t: f64,
    /// Active authored composition frame corresponding to `sample_t`.
    pub frame: f64,
    /// Normalized progress in `0.0..=1.0` across the active playback window (full clip or segment).
    pub progress: f32,
    /// True when holding an explicit end boundary.
    pub hold_end: bool,
    /// True while future frames or timer wakes are needed to keep playing.
    pub advancing: bool,
    /// True when the active sample changed since the previous visible step (or first sample).
    pub changed: bool,
    /// Edge-triggered `true` on the step where a non-looping (`AnimLoop::Once`) playback finishes.
    pub completed: bool,
    /// Effective signed playback rate `d(sample_t) / d(runtime_t)` (`0.0` when idle, paused,
    /// hidden, or held under reduced motion).
    pub velocity: f64,
    /// Next runtime timestamp when the caller should wake and call `step`, or `None` when idle.
    pub next_wake_at: Option<f64>,
}

/// Stateful, deterministic, headless-friendly playback driver for a [`LottieAnimation`].
///
/// Supports play, pause, stop (back to frame 0 / segment start), looping, ping-pong, negative
/// reverse speeds, frame/second/progress seeking, playback segments `[from, to]`, named markers,
/// configurable reduced-motion static frame (defaulting to the first frame with zero wakeups),
/// visibility gating, [`AnimRate`] cadence capping, flat-hold idle sleep, and zero-rebuild
/// [`LiveShape`] synchronization.
#[derive(Clone, Debug)]
pub struct LottiePlayer {
    animation: Arc<LottieAnimation>,
    playing: bool,
    loop_mode: AnimLoop,
    speed: f32,
    rate: AnimRate,
    restart_token: u64,
    segment: Option<[f64; 2]>,
    reduced_motion_frame: f64,
    pending_seek: Option<f64>,
    explicit_seek_active: bool,
    clock: PlaybackClock,
    last_playback: AnimPlayback,
    last_sampled: Option<(f64, bool)>,
    last_sample_wall_t: Option<f64>,
    last_wall_t: f64,
    was_advancing: bool,
    completed: bool,
    rev: u64,
}

impl LottiePlayer {
    /// Creates a player starting in the playing state (`AnimLoop::Once`, `1.0x` speed,
    /// [`AnimRate::DISPLAY_RATE`], reduced-motion static frame at `animation.in_frame()`).
    #[inline]
    pub fn new(animation: impl Into<Arc<LottieAnimation>>) -> Self {
        Self::new_inner(animation.into())
    }

    fn new_inner(animation: Arc<LottieAnimation>) -> Self {
        let in_frame = animation.in_frame();
        Self {
            animation,
            playing: true,
            loop_mode: AnimLoop::Once,
            speed: 1.0,
            rate: AnimRate::DISPLAY_RATE,
            restart_token: 0,
            segment: None,
            reduced_motion_frame: in_frame,
            pending_seek: None,
            explicit_seek_active: false,
            clock: PlaybackClock::new(),
            last_playback: AnimPlayback::AUTO,
            last_sampled: None,
            last_sample_wall_t: None,
            last_wall_t: 0.0,
            was_advancing: false,
            completed: false,
            rev: 0,
        }
    }

    /// Configures initial playing vs. paused state (builder form).
    #[inline]
    pub const fn with_autoplay(mut self, autoplay: bool) -> Self {
        self.playing = autoplay;
        self
    }

    /// Configures continuous looping (`true` -> [`AnimLoop::Loop`], `false` -> [`AnimLoop::Once`]).
    #[inline]
    pub const fn with_looping(mut self, looping: bool) -> Self {
        self.loop_mode = if looping { AnimLoop::Loop } else { AnimLoop::Once };
        self
    }

    /// Configures explicit [`AnimLoop`] mode (`Once`, `Loop`, or `PingPong`).
    #[inline]
    pub const fn with_loop_mode(mut self, mode: AnimLoop) -> Self {
        self.loop_mode = mode;
        self
    }

    /// Configures signed playback speed multiplier (negative values play in reverse).
    #[inline]
    pub const fn with_speed(mut self, speed: f32) -> Self {
        self.speed = if speed.is_finite() { speed } else { 1.0 };
        self
    }

    /// Configures sampling rate cap ([`AnimRate::DISPLAY_RATE`] or capped Hz).
    #[inline]
    pub const fn with_rate(mut self, rate: AnimRate) -> Self {
        self.rate = rate;
        self
    }

    /// Shorthand for `.with_rate(AnimRate::from_fps(fps))`.
    #[inline]
    pub const fn with_fps(self, fps: f32) -> Self {
        self.with_rate(AnimRate::from_fps(fps))
    }

    /// Configures the static authored frame held under reduced motion (defaults to `in_frame`).
    #[inline]
    pub fn with_reduced_motion_frame(mut self, frame: f64) -> Self {
        self.set_reduced_motion_frame(frame);
        self
    }

    /// Restricts playback to authored frame range `[from_frame, to_frame]` (builder form).
    pub fn with_segment_frames(mut self, from_frame: f64, to_frame: f64) -> Self {
        self.set_segment_frames(from_frame, to_frame);
        self
    }

    /// Returns the attached [`LottieAnimation`].
    #[inline]
    pub fn animation(&self) -> &Arc<LottieAnimation> {
        &self.animation
    }

    /// Returns the underlying retained [`VectorScene`].
    #[inline]
    pub fn scene(&self) -> &Arc<VectorScene> {
        self.animation.scene()
    }

    /// Constructs a standalone [`VectorPlayer`] sharing the same retained [`VectorScene`],
    /// playback configuration, and sampling rate.
    pub fn to_vector_player(&self) -> VectorPlayer {
        VectorPlayer::new(Arc::clone(self.animation.scene()))
            .with_playback(self.active_playback())
            .with_rate(self.rate)
    }

    #[inline]
    fn active_window(&self) -> (f64, f64) {
        match self.segment {
            Some([s, e]) => (s, e),
            None => (0.0, self.animation.duration_secs()),
        }
    }

    #[inline]
    fn active_playback(&self) -> AnimPlayback {
        let mut pb = if self.playing {
            AnimPlayback::play()
                .loop_mode(self.loop_mode)
                .speed(self.speed)
        } else {
            AnimPlayback::paused()
        };
        if self.restart_token != 0 && self.playing {
            pb = pb.restart(self.restart_token);
        }
        pb
    }

    /// Starts or resumes playback. If a non-looping clip already completed, restarts from the
    /// starting boundary of the active window.
    pub fn play(&mut self) {
        if self.completed && self.loop_mode == AnimLoop::Once {
            self.completed = false;
            self.was_advancing = false;
            self.restart_token = self.restart_token.wrapping_add(1);
        }
        self.explicit_seek_active = false;
        self.playing = true;
    }

    /// Pauses playback at the current position.
    #[inline]
    pub fn pause(&mut self) {
        self.playing = false;
        self.was_advancing = false;
    }

    /// Stops playback and rewinds immediately to frame 0 (or the active segment start).
    pub fn stop(&mut self) {
        let (win_start, _) = self.active_window();
        self.playing = false;
        self.completed = false;
        self.was_advancing = false;
        self.explicit_seek_active = false;
        self.pending_seek = Some(0.0);
        self.last_sampled = Some((win_start, false));
        self.last_sample_wall_t = None;
        self.rev = self.rev.wrapping_add(1);
    }

    /// Enables or disables continuous looping.
    #[inline]
    pub fn set_looping(&mut self, looping: bool) {
        self.loop_mode = if looping { AnimLoop::Loop } else { AnimLoop::Once };
        if looping {
            self.completed = false;
        }
    }

    /// Sets explicit [`AnimLoop`] mode (`Once`, `Loop`, or `PingPong`).
    #[inline]
    pub fn set_loop_mode(&mut self, mode: AnimLoop) {
        self.loop_mode = mode;
        if mode != AnimLoop::Once {
            self.completed = false;
        }
    }

    /// Sets signed playback speed multiplier (negative values reverse playback).
    #[inline]
    pub fn set_speed(&mut self, speed: f32) {
        if speed.is_finite() {
            self.speed = speed;
        }
    }

    /// Sets sampling frequency cap.
    #[inline]
    pub fn set_rate(&mut self, rate: AnimRate) {
        self.rate = rate;
    }

    /// Shorthand for `self.set_rate(AnimRate::from_fps(fps))`.
    #[inline]
    pub fn set_fps(&mut self, fps: f32) {
        self.set_rate(AnimRate::from_fps(fps));
    }

    /// Configures the static authored frame held when reduced motion is enabled.
    pub fn set_reduced_motion_frame(&mut self, frame: f64) {
        if frame.is_finite() {
            self.reduced_motion_frame =
                frame.clamp(self.animation.in_frame(), self.animation.out_frame());
        }
    }

    /// Seeks to `secs` in scene time (clamped to the active window). Preserves playing/paused
    /// state so calling `seek_*` while playing continues from the new position.
    pub fn seek_secs(&mut self, secs: f64) {
        let (win_start, win_end) = self.active_window();
        let win_dur = (win_end - win_start).max(0.0);
        let target = if secs.is_finite() { secs.clamp(win_start, win_end) } else { win_start };
        let local = (target - win_start).clamp(0.0, win_dur);
        let hold_end = local >= win_dur - EPS && win_dur > 0.0;
        self.pending_seek = Some(local);
        self.explicit_seek_active = !self.playing;
        self.completed = false;
        self.last_sampled = Some((target, hold_end));
        self.last_sample_wall_t = None;
        self.rev = self.rev.wrapping_add(1);
    }

    /// Seeks to authored composition `frame`.
    pub fn seek_frame(&mut self, frame: f64) {
        let secs = self.animation.frame_to_secs(frame);
        self.seek_secs(secs);
    }

    /// Seeks to normalized `progress` (`0.0..=1.0`) within the active playback window.
    pub fn seek_progress(&mut self, progress: f32) {
        let p = if progress.is_finite() { progress.clamp(0.0, 1.0) as f64 } else { 0.0 };
        let (win_start, win_end) = self.active_window();
        let target = win_start + (win_end - win_start).max(0.0) * p;
        self.seek_secs(target);
    }

    /// Restricts playback to authored frame range `[from_frame, to_frame]`, rewinding the cursor
    /// to the segment start.
    pub fn set_segment_frames(&mut self, from_frame: f64, to_frame: f64) {
        let s0 = self.animation.frame_to_secs(from_frame);
        let s1 = self.animation.frame_to_secs(to_frame);
        let (lo, hi) = if s0 <= s1 { (s0, s1) } else { (s1, s0) };
        self.segment = Some([lo, hi]);
        self.completed = false;
        self.was_advancing = false;
        self.pending_seek = Some(0.0);
        self.last_sampled = Some((lo, false));
        self.last_sample_wall_t = None;
        self.rev = self.rev.wrapping_add(1);
    }

    /// Selects and starts playing a named marker segment. Returns `false` if no marker with `name`
    /// exists in the composition.
    pub fn play_marker(&mut self, name: &str) -> bool {
        let Some(marker) = self.animation.marker(name) else {
            return false;
        };
        let from = marker.frame;
        let to = if marker.duration_frames > 0.0 {
            marker.end_frame()
        } else {
            self.animation.out_frame()
        };
        self.set_segment_frames(from, to);
        self.play();
        true
    }

    /// Clears any active segment restriction so playback spans the full composition.
    pub fn clear_segment(&mut self) {
        if self.segment.take().is_some() {
            self.completed = false;
            self.was_advancing = false;
            self.pending_seek = Some(0.0);
            self.last_sampled = Some((0.0, false));
            self.last_sample_wall_t = None;
            self.rev = self.rev.wrapping_add(1);
        }
    }

    /// True when playback is currently playing (not paused/stopped).
    #[inline]
    pub const fn is_playing(&self) -> bool {
        self.playing
    }

    /// True when looping continuously ([`AnimLoop::Loop`] or [`AnimLoop::PingPong`]).
    #[inline]
    pub const fn is_looping(&self) -> bool {
        !matches!(self.loop_mode, AnimLoop::Once)
    }

    /// True when a finite `Once` play has reached its endpoint and stopped.
    #[inline]
    pub const fn is_completed(&self) -> bool {
        self.completed
    }

    /// Configured signed speed multiplier.
    #[inline]
    pub const fn speed(&self) -> f32 {
        self.speed
    }

    /// Current sampled clip timestamp in scene seconds.
    #[inline]
    pub fn position_secs(&self) -> f64 {
        self.last_sampled.map_or_else(|| self.active_window().0, |(t, _)| t)
    }

    /// Current sampled authored composition frame.
    #[inline]
    pub fn current_frame(&self) -> f64 {
        self.animation.secs_to_frame(self.position_secs())
    }

    /// Current normalized progress in `0.0..=1.0` within the active playback window.
    #[inline]
    pub fn progress(&self) -> f32 {
        let (win_start, win_end) = self.active_window();
        let dur = (win_end - win_start).max(0.0);
        if dur <= EPS {
            0.0
        } else {
            ((self.position_secs() - win_start) / dur).clamp(0.0, 1.0) as f32
        }
    }

    /// Monotonic revision incremented on every changed visible step or seek.
    #[inline]
    pub const fn rev(&self) -> u64 {
        self.rev
    }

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

    #[inline]
    pub(super) fn current_sample_state(&self) -> (f64, bool) {
        self.last_sampled.unwrap_or_else(|| (self.active_window().0, false))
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
