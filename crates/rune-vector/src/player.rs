//! Shared playback, sampling-rate, reduced-motion, visibility, and idle-sleep controller
//! ([`VectorPlayer`]) for retained [`VectorScene`]s.
//!
//! Directly reuses [`AnimPlayback`], [`AnimLoop`], [`PlaybackClock`], and [`AnimRate`] from
//! `rune-motion` so large multicolour vector scenes share identical playback semantics with
//! animated SVG icons.

use std::sync::Arc;

use rune_motion::{AnimLoop, AnimPlayback, AnimRate, PlaybackClock};

use rune_core::live::Live;
use rune_shape::{LiveShape, Shape};

use super::scene::{VectorFit, VectorScene};
use super::track::TrackActivity;

const EPS: f64 = 1e-9;

/// Result of advancing a [`VectorPlayer`] to a runtime timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VectorStep {
    /// Active normalized clip timestamp in seconds (`>= 0.0`).
    pub sample_t: f64,
    /// True when holding an explicit end boundary (`Progress(1.0)`, finished forward `Once`,
    /// `PingPong` apex, or reverse `Loop` start at `duration`).
    pub hold_end: bool,
    /// True while future frames or timer wakes are needed to keep playing.
    pub advancing: bool,
    /// True when the active sample changed since the previous visible step (or first sample).
    pub changed: bool,
    /// Effective signed playback rate `d(sample_t) / d(runtime_t)` (`0.0` when idle or hidden).
    pub velocity: f64,
    /// Next runtime timestamp when the caller should wake and call [`VectorPlayer::step`]:
    /// - `None` when idle, paused, hidden, static, finished, or held under reduced motion.
    /// - `Some(now)` when riding [`AnimRate::DISPLAY_RATE`] across an actively changing segment.
    /// - `Some(t > now)` when capped by [`AnimRate`] or sleeping across a flat hold.
    pub next_wake_at: Option<f64>,
}

impl VectorStep {
    /// A step at `(sample_t, hold_end)` advancing at `velocity` exactly while a wake is due.
    fn new(sample: (f64, bool), changed: bool, velocity: f64, wake: Option<f64>) -> Self {
        let advancing = wake.is_some();
        Self {
            sample_t: sample.0,
            hold_end: sample.1,
            advancing,
            changed,
            velocity: if advancing { velocity } else { 0.0 },
            next_wake_at: wake,
        }
    }
}

/// Stateful, renderer-agnostic playback driver pairing a [`VectorScene`] with [`AnimPlayback`],
/// [`AnimRate`], visibility gating, reduced-motion handling, flat-hold idle sleep, and
/// zero-rebuild [`LiveShape`] synchronization.
#[derive(Clone, Debug)]
pub struct VectorPlayer {
    scene: Arc<VectorScene>,
    playback: AnimPlayback,
    rate: AnimRate,
    clock: PlaybackClock,
    last_playback: AnimPlayback,
    last_sampled: Option<(f64, bool)>,
    last_sample_wall_t: Option<f64>,
    last_wall_t: f64,
    rev: u64,
}

impl VectorPlayer {
    /// Creates a player starting with [`AnimPlayback::AUTO`] and [`AnimRate::DISPLAY_RATE`].
    pub fn new(scene: impl Into<Arc<VectorScene>>) -> Self {
        Self {
            scene: scene.into(),
            playback: AnimPlayback::AUTO,
            rate: AnimRate::DISPLAY_RATE,
            clock: PlaybackClock::new(),
            last_playback: AnimPlayback::AUTO,
            last_sampled: None,
            last_sample_wall_t: None,
            last_wall_t: 0.0,
            rev: 0,
        }
    }

    /// Configures initial [`AnimPlayback`] (builder form).
    #[inline]
    pub const fn with_playback(mut self, playback: AnimPlayback) -> Self {
        self.playback = playback;
        self
    }

    /// Configures initial [`AnimRate`] (builder form).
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

    /// Returns the attached scene.
    #[inline]
    pub fn scene(&self) -> &Arc<VectorScene> {
        &self.scene
    }

    /// Replaces the scene and invalidates the cached sample so the next visible [`Self::step`]
    /// reports `changed = true`. Preserves playback cursor continuity.
    pub fn set_scene(&mut self, scene: impl Into<Arc<VectorScene>>) {
        self.scene = scene.into();
        self.invalidate();
    }

    /// Current playback configuration.
    #[inline]
    pub const fn playback(&self) -> AnimPlayback {
        self.playback
    }

    /// Updates playback configuration without jumping the clip cursor (play/pause/reverse/speed
    /// transitions remain continuous via [`PlaybackClock`]).
    #[inline]
    pub fn set_playback(&mut self, playback: AnimPlayback) {
        self.playback = playback;
    }

    /// Current sampling frequency configuration.
    #[inline]
    pub const fn rate(&self) -> AnimRate {
        self.rate
    }

    /// Updates sampling frequency (`AnimRate::DISPLAY_RATE` or capped Hz `>= 1.0`).
    #[inline]
    pub fn set_rate(&mut self, rate: AnimRate) {
        self.rate = rate;
    }

    /// Shorthand for `self.set_rate(AnimRate::from_fps(fps))`.
    #[inline]
    pub fn set_fps(&mut self, fps: f32) {
        self.set_rate(AnimRate::from_fps(fps));
    }

    /// Current sampled clip timestamp in seconds (`0.0` before the first visible step).
    #[inline]
    pub fn position(&self) -> f64 {
        self.last_sampled.map_or(0.0, |(t, _)| t)
    }

    /// Whether the current sampled position holds the explicit end boundary.
    #[inline]
    pub fn hold_end(&self) -> bool {
        self.last_sampled.is_some_and(|(_, h)| h)
    }

    /// Monotonic revision incremented every time a visible step yields a changed sample.
    #[inline]
    pub const fn rev(&self) -> u64 {
        self.rev
    }

    /// Forces the next visible step to emit `changed = true`.
    #[inline]
    pub fn invalidate(&mut self) {
        self.last_sampled = None;
        self.last_sample_wall_t = None;
    }

    /// Advances playback to runtime timestamp `now` (seconds) under `reduced_motion` and
    /// `visible` gates, applying [`AnimRate`] pacing and flat-hold idle-sleep scheduling.
    pub fn step(&mut self, now: f64, reduced_motion: bool, visible: bool) -> VectorStep {
        self.step_with_playback(self.playback, now, reduced_motion, visible)
    }

    /// Like [`Self::step`], overriding playback with an explicit normalized progress read from a
    /// live [`Live<f32>`] handle (for scroll, gesture, or application-state scrubbing) without
    /// mutating the player's stored [`AnimPlayback`]. Honored even under reduced motion.
    pub fn step_with_progress(
        &mut self,
        progress: &Live<f32>,
        now: f64,
        reduced_motion: bool,
        visible: bool,
    ) -> VectorStep {
        let override_pb = AnimPlayback::progress(progress.get());
        self.step_with_playback(override_pb, now, reduced_motion, visible)
    }

    fn step_with_playback(
        &mut self,
        playback: AnimPlayback,
        mut now: f64,
        reduced: bool,
        visible: bool,
    ) -> VectorStep {
        if !now.is_finite() {
            now = self.last_wall_t;
        }
        self.last_wall_t = now;
        if !visible {
            return VectorStep::new(self.last_sampled.unwrap_or((0.0, false)), false, 0.0, None);
        }
        if self.scene.is_static() {
            let changed = self.last_sampled != Some((0.0, false));
            if changed {
                self.rev = self.rev.wrapping_add(1);
                self.last_sampled = Some((0.0, false));
                self.last_sample_wall_t = Some(now);
            }
            self.last_playback = playback;
            return VectorStep::new((0.0, false), changed, 0.0, None);
        }
        let (dur, is_indef) = (self.scene.duration() as f64, self.scene.is_indefinite());
        let raw = self.clock.advance(playback, dur, is_indef, now, reduced);
        let step_secs = self.rate.step_secs();
        // Enforce capped sampling cadence while playback parameters are unchanged and advancing.
        if let Some(step_secs) = step_secs
            && raw.advancing
            && playback == self.last_playback
            && let Some(prev) = self.last_sampled
            && let Some(prev_wall) = self.last_sample_wall_t
            && now >= prev_wall
            && (now - prev_wall) + EPS < step_secs
        {
            let hold_wake = self.hold_wake(playback, prev.0, raw.velocity, now);
            let next_wake_at = hold_wake.map(|hw| hw.max(prev_wall + step_secs));
            return VectorStep::new(prev, false, raw.velocity, next_wake_at);
        }
        let eff_t = self.scene.normalize_time(raw.sample_t, raw.hold_end);
        let changed = self.last_sampled.is_none_or(|(prev_t, prev_hold)| {
            (eff_t - prev_t).abs() > EPS || raw.hold_end != prev_hold
        });
        if changed {
            self.rev = self.rev.wrapping_add(1);
        }
        self.last_sampled = Some((eff_t, raw.hold_end));
        self.last_sample_wall_t = Some(now);
        self.last_playback = playback;
        // A paused or finished clip sleeps: zero velocity never wakes.
        let velocity = if raw.advancing { raw.velocity } else { 0.0 };
        let cap = |hw: f64| step_secs.map_or(hw, |s| hw.max(now + s));
        let next_wake_at = self.hold_wake(playback, eff_t, velocity, now).map(cap);
        VectorStep::new((eff_t, raw.hold_end), changed, raw.velocity, next_wake_at)
    }

    /// When the next frame is due moving at velocity `v` from `eff_t`: `now` while the scene
    /// changes, the end of a flat hold, or the clip's end when looping; `None` when nothing will.
    fn hold_wake(&self, playback: AnimPlayback, eff_t: f64, v: f64, now: f64) -> Option<f64> {
        let (speed, forward, dur) = (v.abs(), v > 0.0, self.scene.duration() as f64);
        if !speed.is_finite() || speed <= EPS {
            return None;
        }
        // Clip time left before playback reaches `to` in its direction.
        let left = |to: f64| if forward { to - eff_t } else { eff_t - to };
        let wake = |to: f64| Some(now + left(to).max(0.0) / speed);
        match self.scene.activity_at(eff_t, forward) {
            TrackActivity::Changing => Some(now),
            TrackActivity::HoldUntil(target) => wake(target),
            TrackActivity::Static => match playback.resolve_loop(self.scene.is_indefinite()) {
                AnimLoop::Once => None,
                AnimLoop::Loop | AnimLoop::PingPong if dur <= 0.0 => None,
                AnimLoop::Loop | AnimLoop::PingPong => wake(if forward { dur } else { 0.0 }),
            },
        }
    }

    /// Samples the scene at the player's current position into a new [`Shape`].
    pub fn sample_shape(&self) -> Shape {
        let mut out = Shape::with_capacity(self.scene.nodes().len());
        self.sample_into(&mut out);
        out
    }

    /// Clears `out` (reusing its allocated capacity) and samples at the player's current position.
    pub fn sample_into(&self, out: &mut Shape) {
        let (t, hold_end) = self.last_sampled.unwrap_or((0.0, false));
        self.scene.sample_into_at(t, hold_end, out);
    }

    /// Clears `out` and samples at the player's current position fitted into `viewport`.
    pub fn sample_into_in(&self, viewport: [f32; 2], fit: VectorFit, out: &mut Shape) {
        let (t, hold_end) = self.last_sampled.unwrap_or((0.0, false));
        self.scene.sample_into_in(viewport, t, hold_end, fit, out);
    }

    /// Evaluates the current frame into a capacity-recycled [`LiveShape`] buffer without holding
    /// the lock during scene evaluation. Returns `true` when the emitted [`Shape`] changed and
    /// woke subscribers.
    pub fn sync_live_shape(&self, live: &LiveShape) -> bool {
        let (t, hold_end) = self.last_sampled.unwrap_or((0.0, false));
        live.update(|mut buf| {
            self.scene.sample_into_at(t, hold_end, &mut buf);
            buf
        })
    }

    /// Like [`Self::sync_live_shape`], placing the scene inside `viewport` using `fit`.
    pub fn sync_live_shape_in(&self, live: &LiveShape, viewport: [f32; 2], fit: VectorFit) -> bool {
        let (t, end) = self.last_sampled.unwrap_or((0.0, false));
        live.update(|mut buf| {
            self.scene.sample_into_in(viewport, t, end, fit, &mut buf);
            buf
        })
    }

    /// Convenience helper calling [`Self::step`] and syncing `live` only when `step.changed` is
    /// `true`.
    pub fn step_and_sync(
        &mut self,
        now: f64,
        reduced_motion: bool,
        visible: bool,
        live: &LiveShape,
    ) -> VectorStep {
        let step = self.step(now, reduced_motion, visible);
        if step.changed {
            self.sync_live_shape(live);
        }
        step
    }
}
