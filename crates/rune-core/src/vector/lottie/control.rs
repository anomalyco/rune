//! Thread-safe, cloneable playback handle ([`LottieControl`]) driving Rune's `lottie` /
//! `lottie_fit` elements with zero view rebuilds via [`LiveRev`].

use std::fmt;
use std::sync::{Arc, Mutex};

use rune_motion::{AnimLoop, AnimRate};

use crate::live::{Live, LiveRev};
use crate::shape::Shape;
use crate::sync::lock_unpoisoned;

use super::limits::LottieAnimation;
use super::player::{LottiePlayer, LottieStep};
use super::super::scene::VectorFit;

type CompleteCallback = Arc<dyn Fn() + Send + Sync>;

struct ControlInner {
    player: Mutex<LottiePlayer>,
    callbacks: Mutex<Vec<CompleteCallback>>,
    rev: LiveRev,
}

/// Cloneable, thread-safe playback controller driving Rune's `lottie` / `lottie_fit` elements
/// with zero view rebuilds via [`LiveRev`].
#[derive(Clone)]
pub struct LottieControl {
    inner: Arc<ControlInner>,
}

impl fmt::Debug for LottieControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let p = lock_unpoisoned(&self.inner.player);
        f.debug_struct("LottieControl")
            .field("playing", &p.is_playing())
            .field("frame", &p.current_frame())
            .field("rev", &self.inner.rev.get())
            .finish_non_exhaustive()
    }
}

impl LottieControl {
    /// Creates a new controller for `animation` starting in the playing state.
    pub fn new(animation: impl Into<Arc<LottieAnimation>>) -> Self {
        Self::from_player(LottiePlayer::new(animation))
    }

    /// Wraps an already configured [`LottiePlayer`].
    pub fn from_player(player: LottiePlayer) -> Self {
        Self {
            inner: Arc::new(ControlInner {
                player: Mutex::new(player),
                callbacks: Mutex::new(Vec::new()),
                rev: LiveRev::new(),
            }),
        }
    }

    /// The [`LiveRev`] bumped whenever the displayed frame changes (used by `lottie` elements).
    #[inline]
    pub fn rev(&self) -> &LiveRev {
        &self.inner.rev
    }

    /// Returns the attached [`LottieAnimation`].
    pub fn animation(&self) -> Arc<LottieAnimation> {
        Arc::clone(lock_unpoisoned(&self.inner.player).animation())
    }

    /// Starts or resumes playback.
    pub fn play(&self) {
        lock_unpoisoned(&self.inner.player).play();
    }

    /// Pauses playback at the current frame.
    pub fn pause(&self) {
        lock_unpoisoned(&self.inner.player).pause();
    }

    /// Stops playback and rewinds to frame 0 (or segment start), waking mounted elements.
    pub fn stop(&self) {
        lock_unpoisoned(&self.inner.player).stop();
        self.inner.rev.bump();
    }

    /// Enables or disables continuous looping.
    pub fn set_looping(&self, looping: bool) {
        lock_unpoisoned(&self.inner.player).set_looping(looping);
    }

    /// Sets explicit [`AnimLoop`] mode.
    pub fn set_loop_mode(&self, mode: AnimLoop) {
        lock_unpoisoned(&self.inner.player).set_loop_mode(mode);
    }

    /// Sets signed playback speed multiplier.
    pub fn set_speed(&self, speed: f32) {
        lock_unpoisoned(&self.inner.player).set_speed(speed);
    }

    /// Sets sampling cadence cap.
    pub fn set_rate(&self, rate: AnimRate) {
        lock_unpoisoned(&self.inner.player).set_rate(rate);
    }

    /// Shorthand for `self.set_rate(AnimRate::from_fps(fps))`.
    pub fn set_fps(&self, fps: f32) {
        lock_unpoisoned(&self.inner.player).set_fps(fps);
    }

    /// Configures the static authored frame held under reduced motion.
    pub fn set_reduced_motion_frame(&self, frame: f64) {
        lock_unpoisoned(&self.inner.player).set_reduced_motion_frame(frame);
    }

    /// Seeks to scene seconds `secs` and wakes mounted elements.
    pub fn seek_secs(&self, secs: f64) {
        lock_unpoisoned(&self.inner.player).seek_secs(secs);
        self.inner.rev.bump();
    }

    /// Seeks to authored composition `frame` and wakes mounted elements.
    pub fn seek_frame(&self, frame: f64) {
        lock_unpoisoned(&self.inner.player).seek_frame(frame);
        self.inner.rev.bump();
    }

    /// Seeks to normalized `progress` (`0.0..=1.0`) and wakes mounted elements.
    pub fn seek_progress(&self, progress: f32) {
        lock_unpoisoned(&self.inner.player).seek_progress(progress);
        self.inner.rev.bump();
    }

    /// Restricts playback to authored frame range `[from_frame, to_frame]`.
    pub fn set_segment_frames(&self, from_frame: f64, to_frame: f64) {
        lock_unpoisoned(&self.inner.player).set_segment_frames(from_frame, to_frame);
        self.inner.rev.bump();
    }

    /// Plays a named marker segment. Returns `false` if no marker with `name` exists.
    pub fn play_marker(&self, name: &str) -> bool {
        let ok = lock_unpoisoned(&self.inner.player).play_marker(name);
        if ok {
            self.inner.rev.bump();
        }
        ok
    }

    /// Clears any active segment restriction.
    pub fn clear_segment(&self) {
        lock_unpoisoned(&self.inner.player).clear_segment();
        self.inner.rev.bump();
    }

    /// Registers a completion callback invoked outside internal locks whenever a finite
    /// (`AnimLoop::Once`) play finishes.
    pub fn on_complete(&self, callback: impl Fn() + Send + Sync + 'static) {
        lock_unpoisoned(&self.inner.callbacks).push(Arc::new(callback));
    }

    /// Advances playback to `now` (seconds), bumps [`Self::rev`] when the frame changes, and
    /// fires registered completion callbacks outside locks when a finite play completes.
    pub fn step(&self, now: f64, reduced_motion: bool, visible: bool) -> LottieStep {
        let step = lock_unpoisoned(&self.inner.player).step(now, reduced_motion, visible);
        self.notify_after_step(step);
        step
    }

    /// Advances playback driven by a [`Live<f32>`] normalized progress handle.
    pub fn step_with_progress(
        &self,
        progress: &Live<f32>,
        now: f64,
        reduced_motion: bool,
        visible: bool,
    ) -> LottieStep {
        let step = lock_unpoisoned(&self.inner.player).step_with_progress(
            progress,
            now,
            reduced_motion,
            visible,
        );
        self.notify_after_step(step);
        step
    }

    fn notify_after_step(&self, step: LottieStep) {
        if step.changed {
            self.inner.rev.bump();
        }
        if step.completed {
            let cbs: Vec<CompleteCallback> = lock_unpoisoned(&self.inner.callbacks).clone();
            for cb in cbs {
                cb();
            }
        }
    }

    /// True when playing.
    pub fn is_playing(&self) -> bool {
        lock_unpoisoned(&self.inner.player).is_playing()
    }

    /// True when looping continuously.
    pub fn is_looping(&self) -> bool {
        lock_unpoisoned(&self.inner.player).is_looping()
    }

    /// True when a finite play has finished.
    pub fn is_completed(&self) -> bool {
        lock_unpoisoned(&self.inner.player).is_completed()
    }

    /// Current signed speed multiplier.
    pub fn speed(&self) -> f32 {
        lock_unpoisoned(&self.inner.player).speed()
    }

    /// Current sampled authored composition frame.
    pub fn current_frame(&self) -> f64 {
        lock_unpoisoned(&self.inner.player).current_frame()
    }

    /// Current sampled scene timestamp in seconds.
    pub fn position_secs(&self) -> f64 {
        lock_unpoisoned(&self.inner.player).position_secs()
    }

    /// Current normalized progress in `0.0..=1.0`.
    pub fn progress(&self) -> f32 {
        lock_unpoisoned(&self.inner.player).progress()
    }

    /// Samples the current frame fitted into `viewport` without holding internal locks during
    /// scene evaluation.
    pub fn sample_into_in(&self, viewport: [f32; 2], fit: VectorFit, out: &mut Shape) {
        let (scene, t, hold_end) = {
            let p = lock_unpoisoned(&self.inner.player);
            let (t, hold_end) = p.current_sample_state();
            (Arc::clone(p.scene()), t, hold_end)
        };
        scene.sample_into_in(viewport, t, hold_end, fit, out);
    }

    /// Samples the current frame into a freshly allocated [`Shape`].
    pub fn sample_shape(&self) -> Shape {
        let (scene, t, hold_end) = {
            let p = lock_unpoisoned(&self.inner.player);
            let (t, hold_end) = p.current_sample_state();
            (Arc::clone(p.scene()), t, hold_end)
        };
        let mut out = Shape::with_capacity(scene.nodes().len());
        scene.sample_into_at(t, hold_end, &mut out);
        out
    }
}
