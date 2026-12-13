//! `App::on_frame_encoded` and gated observation encoded delivery: what each of a window's frames
//! came to, for apps that log or display their own frame timing.

use std::rc::Rc;
use std::time::Duration;

use rune_core::time::Instant;

mod input;
mod reports;

pub use reports::{FrameReports, SavedAttempt};

/// `App::on_frame_encoded`'s hook.
pub type OnFrameEncoded = Box<dyn FnMut(&FrameEncoded)>;

/// Per-frame internal render cache hit/miss counts for one `Drawn` frame.
///
/// Zero hits and zero misses means that subsystem did not execute on this frame (for example, an
/// animation-only or live-only frame with no view commit); callers should treat
/// `hits + misses == 0` as not exercised rather than `0%` or `100%`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCacheCounts {
    /// `memo(...)`, `region(...)`, and `cached(...)` subtree cache hits during this frame's commits.
    pub memo_hits: u32,
    /// `memo(...)`, `region(...)`, and `cached(...)` subtree cache misses (rebuilds) during this frame's commits.
    pub memo_misses: u32,
    /// Retained tree nodes reused via paint-keep during this frame's paint.
    pub paint_hits: u32,
    /// Retained tree nodes freshly painted during this frame's paint.
    pub paint_misses: u32,
}

impl FrameCacheCounts {
    /// Constructs a `FrameCacheCounts` record from host runtime cache statistics.
    #[doc(hidden)]
    #[inline]
    pub const fn new(memo_hits: u32, memo_misses: u32, paint_hits: u32, paint_misses: u32) -> Self {
        Self {
            memo_hits,
            memo_misses,
            paint_hits,
            paint_misses,
        }
    }
}

/// One frame a window ran, as `App::on_frame_encoded` and `FrameObservation::Encoded` report it.
#[derive(Clone, Debug)]
pub struct FrameEncoded {
    at: Instant,
    present_returned: Option<Instant>,
    outcome: FrameOutcome,
    skipped: Option<FrameSkip>,
    window: Option<Rc<str>>,
    seq: u64,
    presents_at: Option<Instant>,
    started: Option<Instant>,
    refresh_hz: Option<f64>,
    update_ms: Option<f64>,
    encode_ms: Option<f64>,
    input_to_frame: Option<Duration>,
    cache_counts: Option<FrameCacheCounts>,
    gpu_stats: Option<super::gpu::FrameGpuStats>,
    urgent_admitted: bool,
}

/// What a frame came to.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameOutcome {
    /// Encoded and submitted to the GPU, then presented: a visible window's frame, its first
    /// frame during creation included, or a hidden launcher's.
    Drawn,
    /// A frame only a timer asked for, whose build draws what is already on screen: it took
    /// no drawable and encoded nothing.
    Unchanged,
    /// Due but not drawn: the window is covered, minimised or occluded, or no drawable came in
    /// time. The runtime may still have stepped. Call [`FrameEncoded::skipped`] for the
    /// per-attempt [`FrameSkip`] reason.
    Skipped,
}

/// Why a [`FrameOutcome::Skipped`] frame attempt did not draw.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameSkip {
    /// No drawable was acquired in time, acquisition hit a transient validation failure, or a
    /// `frame-profile` simulated loop miss fired (`RUNE_MISS_LOOP_FRAMES`). The caller may
    /// retry on the next tick without treating the frame as withdrawn.
    Timeout,
    /// The window was covered, minimised, occluded, or zero-sized, including covered-frame
    /// wakes on GPU/CPU paths and the Unix URL-callback backoff wake.
    Covered,
    /// The surface was outdated (including when a final reconfigure succeeded at the end of
    /// the attempt) or unconfigured, or the GPU device was lost during submission or present.
    Surface,
}

// Generates by-value field getters, each with its own docs.
macro_rules! getters {
    ($($(#[$m:meta])* $f:ident: $T:ty;)*) => {
        $($(#[$m])* pub fn $f(&self) -> $T { self.$f })*
    };
}

impl FrameEncoded {
    /// The window's key (`WindowSpec::new`, `App::window_key`, or `WebIsland::new`; defaults to
    /// `"main"` for `App::run`).
    pub fn window(&self) -> Option<&str> {
        self.window.as_deref()
    }

    getters! {
        /// For `Drawn`, when encoding finished: right after the frame's commands were submitted,
        /// before it was presented. Otherwise, when the window decided to draw nothing.
        at: Instant;
        outcome: FrameOutcome;
        /// Per-attempt reason this frame was skipped: `Some(reason)` whenever
        /// [`outcome`](Self::outcome) is [`FrameOutcome::Skipped`], and `None` for
        /// [`FrameOutcome::Drawn`] and [`FrameOutcome::Unchanged`].
        skipped: Option<FrameSkip>;
        /// This window's reports so far, from 0: one per call, whatever the outcome.
        seq: u64;
        /// The display refresh the window's display link aimed this frame at, when one paced it:
        /// macOS windows that are visible and not being resized. `None` elsewhere, for `Skipped`
        /// frames, and for a frame drawn at once after the window rested (the first after a key
        /// press, say), which aims at the next refresh without waiting for a tick.
        presents_at: Option<Instant>;
        /// For `Drawn`, when the frame started, after its drawable came: `at` minus the update and
        /// the encode. A display-paced window starts each frame on a refresh, so the gaps between
        /// starts are the gaps between frames on screen. `None` otherwise.
        started: Option<Instant>;
        /// The refresh rate of the display the window was on, in Hz: the display link's on macOS
        /// (120 on a ProMotion panel), else what the monitor reports. `None` when neither knows.
        refresh_hz: Option<f64>;
        /// For `Drawn`, the milliseconds from the frame's start (after its drawable came) until the
        /// runtime had built it: events, `poll`, the view, layout and paint. The same value a
        /// compositor gets as `Frame::update_ms`. `None` otherwise.
        update_ms: Option<f64>;
        /// For `Drawn`, the milliseconds from the end of the update until the frame's commands were
        /// submitted (`at`): uploads, the renderer's prepare and draw, or a compositor's `render`.
        /// CPU wall time; not GPU time, and not the wait to present. `None` otherwise.
        encode_ms: Option<f64>;
        /// For `Drawn` on hosts that track per-window input dispatch, elapsed time from the latest
        /// eligible input dispatched to this window before the frame's runtime step until encoding
        /// finished (`at()`). Measures dispatch-to-encoding, not scanout or causality. Each input
        /// pairs once; `None` when no input preceded this frame or the host does not track it.
        input_to_frame: Option<Duration>;
        /// Per-frame memo and paint-keep cache hit/miss counts for `Drawn` frames when supplied by
        /// the host; `None` for `Unchanged`, `Skipped`, or synthetic reports without runtime stats.
        cache_counts: Option<FrameCacheCounts>;
        /// Per-frame GPU draw-call, render-pass, damage-ratio, and optional GPU duration counts
        /// for GPU `Drawn` frames when supplied by the host; `None` for CPU-only, `Unchanged`,
        /// `Skipped`, or synthetic reports without GPU telemetry.
        gpu_stats: Option<super::gpu::FrameGpuStats>;
        /// For `Drawn` on a live window, when the CPU present call returned (right after
        /// `wgpu::Queue::present` or CPU surface present completed, before post-present bookkeeping).
        /// `>= at()`, and distinct from actual display scanout time (see
        /// [`FramePresented::presented_at`](crate::timing::presented::FramePresented::presented_at)). `None` for
        /// `Unchanged`, `Skipped`, and offscreen/headless frames without a window present.
        present_returned: Option<Instant>;
        /// Whether this `Drawn` frame passed macOS display-link pacing via a one-shot urgent
        /// admission (`AppHandle::wake_urgent`,
        /// `AppHandle::update_urgent`, or
        /// `Tx::request_urgent_frame`), bypassing `Wait` once
        /// by advancing the link's target to now. `false` for normal paced or rested frames,
        /// `Unchanged`/`Skipped` frames, and platforms without display-link pacing.
        urgent_admitted: bool;
    }
}
