//! Thread-safe, cloneable playback handle ([`LottieControl`]) driving Rune's `lottie` /
//! `lottie_fit` elements with zero view rebuilds via [`LiveRev`].

use std::fmt;
use std::sync::{Arc, Mutex};

use rune_motion::{AnimLoop, AnimRate};

use rune_core::live::{Live, LiveRev};
use rune_shape::Shape;
use rune_core::sync::lock_unpoisoned;

use super::super::scene::VectorFit;
use super::limits::LottieAnimation;
use super::player::{LottiePlayer, LottieStep};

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

/// Forwards each `fn name(args)` to the locked [`LottiePlayer`]; `=> rev` also bumps
/// [`LottieControl::rev`] so mounted elements wake.
macro_rules! player_setters {
    ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),*) $(=> $rev:ident)?;)*) => {$(
        $(#[$doc])*
        pub fn $name(&self, $($arg: $ty),*) {
            lock_unpoisoned(&self.inner.player).$name($($arg),*);
            $(self.inner.$rev.bump();)?
        }
    )*};
}

/// Reads each `fn name() -> T` from the locked [`LottiePlayer`].
macro_rules! player_getters {
    ($($(#[$doc:meta])* fn $name:ident() -> $ret:ty;)*) => {$(
        $(#[$doc])*
        pub fn $name(&self) -> $ret {
            lock_unpoisoned(&self.inner.player).$name()
        }
    )*};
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

    player_setters! {
        /// Starts or resumes playback.
        fn play();
        /// Pauses playback at the current frame.
        fn pause();
        /// Stops playback and rewinds to frame 0 (or segment start), waking mounted elements.
        fn stop() => rev;
        /// Enables or disables continuous looping.
        fn set_looping(looping: bool);
        /// Sets explicit [`AnimLoop`] mode.
        fn set_loop_mode(mode: AnimLoop);
        /// Sets signed playback speed multiplier.
        fn set_speed(speed: f32);
        /// Sets sampling cadence cap.
        fn set_rate(rate: AnimRate);
        /// Shorthand for `self.set_rate(AnimRate::from_fps(fps))`.
        fn set_fps(fps: f32);
        /// Configures the static authored frame held under reduced motion.
        fn set_reduced_motion_frame(frame: f64);
        /// Seeks to scene seconds `secs` and wakes mounted elements.
        fn seek_secs(secs: f64) => rev;
        /// Seeks to authored composition `frame` and wakes mounted elements.
        fn seek_frame(frame: f64) => rev;
        /// Seeks to normalized `progress` (`0.0..=1.0`) and wakes mounted elements.
        fn seek_progress(progress: f32) => rev;
        /// Restricts playback to authored frame range `[from_frame, to_frame]`.
        fn set_segment_frames(from_frame: f64, to_frame: f64) => rev;
        /// Clears any active segment restriction.
        fn clear_segment() => rev;
    }

    /// Plays a named marker segment. Returns `false` if no marker with `name` exists.
    pub fn play_marker(&self, name: &str) -> bool {
        let ok = lock_unpoisoned(&self.inner.player).play_marker(name);
        if ok {
            self.inner.rev.bump();
        }
        ok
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

    player_getters! {
        /// True when playing.
        fn is_playing() -> bool;
        /// True when looping continuously.
        fn is_looping() -> bool;
        /// True when a finite play has finished.
        fn is_completed() -> bool;
        /// Current signed speed multiplier.
        fn speed() -> f32;
        /// Current sampled authored composition frame.
        fn current_frame() -> f64;
        /// Current sampled scene timestamp in seconds.
        fn position_secs() -> f64;
        /// Current normalized progress in `0.0..=1.0`.
        fn progress() -> f32;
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
