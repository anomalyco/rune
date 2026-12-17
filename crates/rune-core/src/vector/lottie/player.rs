//! Stateful playback driver ([`LottiePlayer`]) and thread-safe element handle
//! ([`LottieControl`](super::LottieControl)) for [`LottieAnimation`] built on [`VectorScene`] and `rune-motion`.

use std::sync::Arc;

use rune_motion::{AnimLoop, AnimPlayback, AnimRate, PlaybackClock};

use super::limits::LottieAnimation;
use super::super::player::VectorPlayer;
use super::super::scene::VectorScene;

mod sample;

const EPS: f64 = 1e-9;

/// Result of advancing a [`LottiePlayer`] or [`LottieControl`](super::LottieControl) to a runtime timestamp.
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
/// [`LiveShape`](crate::shape::LiveShape) synchronization.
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

    #[inline]
    pub(super) fn current_sample_state(&self) -> (f64, bool) {
        self.last_sampled.unwrap_or_else(|| (self.active_window().0, false))
    }
}
