//! `App::on_frame_encoded` and gated observation encoded delivery: what each of a window's frames
//! came to, for apps that log or display their own frame timing.

use std::rc::Rc;
use std::time::Duration;

use rune_core::time::Instant;

mod input;
mod reports;

pub use reports::{FrameReports, SavedAttempt};
pub use rune_core::hosted_surface::{NativeSurfaceId, SampledSurfaceFrame};

/// `App::on_frame_encoded`'s hook.
pub type OnFrameEncoded = Box<dyn FnMut(&FrameEncoded)>;

/// One asynchronously completed scanout/present timing sample correlated to its `FrameEncoded::seq`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CompletedPresentTime {
    /// Per-window frame sequence number matching [`FrameEncoded::seq`].
    pub seq: u64,
    /// Elapsed microseconds between consecutive presented frames on screen (`None` for the first
    /// frame or after a cadence gap).
    pub present_dt_us: Option<u32>,
    /// Signed microseconds by which actual scanout lagged (positive) or beat (negative) the
    /// paced presentation target (`presents_at`), when both are known (`None` on Android API
    /// 26–32, where Choreographer exposes only the frame start timestamp).
    pub target_lag_us: Option<i32>,
}

/// Per-frame presentation headroom and earliest-to-actual delay reported by
/// `VK_GOOGLE_display_timing`, correlated to [`FrameEncoded::seq`].
///
/// Delivered as `FrameObservation::PresentMargin` only on backends that expose
/// `VK_GOOGLE_display_timing` (currently Android Vulkan) and only while the `FrameGate` is
/// enabled. `desired_present_time` is omitted while Rune always requests immediate presentation.
///
/// Driver-reported presentation margins depend on hardware, compositor scheduling, and present
/// mode; interpret them alongside GPU execution time and `PresentWorkerTiming`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PresentMarginTiming {
    /// Per-window frame sequence number matching [`FrameEncoded::seq`].
    pub seq: u64,
    /// How early rendering finished before the presentation deadline, in nanosecond precision.
    /// A valid measured zero margin is preserved as `Some(Duration::ZERO)`.
    pub present_margin: Option<Duration>,
    /// Elapsed time from the earliest possible presentation time to the actual presentation time
    /// (`None` when `earliest_present_time_ns == 0` or
    /// `earliest_present_time_ns > actual_present_time_ns`).
    pub earliest_to_actual: Option<Duration>,
}

impl PresentMarginTiming {
    /// Constructs a `PresentMarginTiming` record.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub const fn new(
        seq: u64,
        present_margin: Option<Duration>,
        earliest_to_actual: Option<Duration>,
    ) -> Self {
        Self {
            seq,
            present_margin,
            earliest_to_actual,
        }
    }
}

/// Canonical execution path taken by a frame attempt on the UI/render pipeline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameExecPath {
    #[default]
    Unknown = 0,
    PoseOnly = 1,
    PoseArm = 2,
    LoopOnly = 3,
    IdlePaintSkip = 4,
    ShapeSplice = 5,
    RetainedSplice = 6,
    PaintKeep = 7,
    Commit = 8,
    DoubleBuildShape = 9,
    RetainedRetry = 10,
    DragResizeSync = 11,
    CpuFirst = 12,
    QuietUnchanged = 13,
    SkippedTimeout = 14,
    SkippedSlotBusy = 15,
    SkippedDrawableNil = 16,
    SkippedCovered = 17,
    SkippedSurface = 18,
}

impl FrameExecPath {
    /// Total number of distinct [`FrameExecPath`] variants.
    pub const COUNT: usize = 19;

    /// Canonical wire names matching discriminant order (`0..COUNT`).
    pub const NAMES: [&'static str; Self::COUNT] = [
        "unknown",
        "pose_only",
        "pose_arm",
        "loop_only",
        "idle_paint_skip",
        "shape_splice",
        "retained_splice",
        "paint_keep",
        "commit",
        "double_build_shape",
        "retained_retry",
        "drag_resize_sync",
        "cpu_first",
        "quiet_unchanged",
        "skipped_timeout",
        "skipped_slot_busy",
        "skipped_drawable_nil",
        "skipped_covered",
        "skipped_surface",
    ];

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PoseOnly,
            2 => Self::PoseArm,
            3 => Self::LoopOnly,
            4 => Self::IdlePaintSkip,
            5 => Self::ShapeSplice,
            6 => Self::RetainedSplice,
            7 => Self::PaintKeep,
            8 => Self::Commit,
            9 => Self::DoubleBuildShape,
            10 => Self::RetainedRetry,
            11 => Self::DragResizeSync,
            12 => Self::CpuFirst,
            13 => Self::QuietUnchanged,
            14 => Self::SkippedTimeout,
            15 => Self::SkippedSlotBusy,
            16 => Self::SkippedDrawableNil,
            17 => Self::SkippedCovered,
            18 => Self::SkippedSurface,
            _ => Self::Unknown,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        Self::NAMES[self as usize]
    }
}

/// Canonical display-link / pacing admission or skip classification for a frame attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FramePacingCode {
    #[default]
    Unknown = 0,
    Tick = 1,
    RestedNow = 2,
    UrgentNow = 3,
    SlotRetry = 4,
    QuietUnclaimed = 5,
    UnpacedAuth = 6,
    UnpacedDeferred = 7,
    SkipStale = 8,
    SkipSubmitGap = 9,
    SkipTargetGap = 10,
    SkipDrain = 11,
}

impl FramePacingCode {
    /// Total number of distinct [`FramePacingCode`] variants.
    pub const COUNT: usize = 12;

    /// Canonical wire names matching discriminant order (`0..COUNT`).
    pub const NAMES: [&'static str; Self::COUNT] = [
        "unknown",
        "tick",
        "rested_now",
        "urgent_now",
        "slot_retry",
        "quiet_unclaimed",
        "unpaced_auth",
        "unpaced_deferred",
        "skip_stale",
        "skip_submit_gap",
        "skip_target_gap",
        "skip_drain",
    ];

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Tick,
            2 => Self::RestedNow,
            3 => Self::UrgentNow,
            4 => Self::SlotRetry,
            5 => Self::QuietUnclaimed,
            6 => Self::UnpacedAuth,
            7 => Self::UnpacedDeferred,
            8 => Self::SkipStale,
            9 => Self::SkipSubmitGap,
            10 => Self::SkipTargetGap,
            11 => Self::SkipDrain,
            _ => Self::Unknown,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        Self::NAMES[self as usize]
    }
}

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
    retired_input: bool,
    cache_counts: Option<FrameCacheCounts>,
    gpu_stats: Option<super::gpu::FrameGpuStats>,
    urgent_admitted: bool,
    exec_path: FrameExecPath,
    pacing_code: FramePacingCode,
    paint_passes: u8,
    present_frame_id: Option<crate::types::FrameId>,
    drawable_seq: Option<u64>,
    presented_translation: Option<rune_motion::Vec2>,
    sampled_surfaces: Vec<SampledSurfaceFrame>,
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

    /// Deduplicated `(surface_id, frame_id)` pairs actually sampled by `El::native_surface` draws
    /// on this `Drawn` frame, in first-drawn order.
    ///
    /// Empty when no native surface was sampled, for `Unchanged` and `Skipped` frames, or when no
    /// encoded-frame hook or active gated observation consumer was subscribed.
    #[inline]
    pub fn sampled_surfaces(&self) -> &[SampledSurfaceFrame] {
        &self.sampled_surfaces
    }

    getters! {
        /// For `Drawn`, when UI-thread encoding finished; otherwise, when the window decided to
        /// draw nothing.
        ///
        /// On synchronous-submit paths (including Windows DX12, where only `queue.present` is
        /// offloaded, and the first frame, capture frames, or non-plain submissions on Android),
        /// this is stamped right after inline `queue.submit` returns, before presentation. On
        /// steady-state Android Vulkan frames where submission is offloaded to `PresentWorker`,
        /// this is stamped right after UI-thread encoding and worker handoff; because the job is
        /// enqueued before `at()` is recorded, the worker executes asynchronously and its
        /// submission may begin or even finish before `at()` (so
        /// [`PresentWorkerTiming::submit`](crate::timing::build::PresentWorkerTiming::submit)'s
        /// `completed_at` can overlap with or precede `at()`, though it typically completes
        /// afterward).
        at: Instant;
        outcome: FrameOutcome;
        /// Per-attempt reason this frame was skipped: `Some(reason)` whenever
        /// [`outcome`](Self::outcome) is [`FrameOutcome::Skipped`], and `None` for
        /// [`FrameOutcome::Drawn`] and [`FrameOutcome::Unchanged`].
        skipped: Option<FrameSkip>;
        /// This window's reports so far, from 0: one per call, whatever the outcome.
        seq: u64;
        /// The display refresh the window's display link aimed this frame at, when one paced it:
        /// the platform display link's target presentation timestamp on macOS
        /// (`CADisplayLink.targetTimestamp` on macOS 14+, `CVDisplayLink` output timestamp on
        /// macOS 12–13; visible, not resizing) and iOS (`CADisplayLink.targetTimestamp`), or the
        /// preferred `Choreographer.FrameTimeline` expected presentation time on Android API 33+.
        /// `None` elsewhere (including Android API 26–32, where Choreographer exposes only the
        /// frame start timestamp), for `Skipped` frames, and for a frame drawn at once after the
        /// window rested (the first after a key press, say), which aims at the next refresh
        /// without waiting for a tick.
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
        /// For `Drawn`, UI-thread CPU wall time in milliseconds from the end of `Runtime` update
        /// to [`at()`](Self::at) (excluding
        /// [`FrameStage::Acquire`](crate::timing::stage::FrameStage::Acquire) wait, including any
        /// wait on a prior `PresentWorker` job). Covers uploads, the renderer's prepare and draw
        /// (or a compositor's `render`), and either inline `queue.submit` or `PresentWorker`
        /// handoff when Android Vulkan submission is offloaded. Excludes off-thread
        /// [`PresentWorkerTiming`](crate::timing::build::PresentWorkerTiming) CPU durations, the
        /// wait to present, and GPU execution time. `None` otherwise.
        encode_ms: Option<f64>;
        /// For `Drawn` on hosts that track per-window input dispatch, elapsed time from the latest
        /// eligible input dispatched to this window before the frame's runtime step until
        /// [`at()`](Self::at) (the UI-thread `PresentWorker` handoff when Android Vulkan
        /// submission is offloaded). Measures dispatch-to-encoding, not worker submission,
        /// scanout, or causality. Each input pairs once; `None` when no input preceded this frame
        /// or the host does not track it.
        input_to_frame: Option<Duration>;
        /// Whether this UI-thread `Skipped` attempt cleared pending, latched, or post-latch input
        /// tracked for [`input_to_frame`](Self::input_to_frame). Always `false` for `Drawn`,
        /// `Unchanged`, skips with no tracked input, and buffered off-thread skips (such as
        /// drained pose-lease timeouts, which leave the UI input timer untouched). Pair with
        /// [`skipped`](Self::skipped) to distinguish `Timeout`, `Surface`, and `Covered`.
        retired_input: bool;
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
        /// `Unchanged`, `Skipped`, offscreen/headless frames without a window present, and Android
        /// Vulkan frames whose presentation is offloaded to `PresentWorker` (correlate
        /// [`PresentWorkerTiming::present`](crate::timing::build::PresentWorkerTiming::present) by
        /// [`seq()`](Self::seq) instead).
        present_returned: Option<Instant>;
        /// Whether this `Drawn` frame passed macOS display-link pacing via a one-shot urgent
        /// admission (`AppHandle::wake_urgent`,
        /// `AppHandle::update_urgent`, or
        /// `Tx::request_urgent_frame`), bypassing `Wait` once
        /// by advancing the link's target to now. `false` for normal paced or rested frames,
        /// `Unchanged`/`Skipped` frames, and platforms without display-link pacing.
        urgent_admitted: bool;
        /// Canonical execution path taken by this frame attempt (`FrameExecPath::Unknown` when
        /// unspecified by the host).
        exec_path: FrameExecPath;
        /// Canonical pacing admission or skip code for this frame attempt (`FramePacingCode::Unknown`
        /// when unspecified by the host).
        pacing_code: FramePacingCode;
        /// Number of paint passes executed for this frame (defaults to `1`).
        paint_passes: u8;
        /// Presenter [`FrameId`](crate::types::FrameId) correlated with this `Drawn` frame when a
        /// retained layer was composited or presented via an off-UI-thread lease; `None` otherwise.
        present_frame_id: Option<crate::types::FrameId>;
        /// Platform drawable sequence number correlated with this `Drawn` frame (for example
        /// Metal's monotonic drawable sequence); `None` when unavailable or undrawn.
        drawable_seq: Option<u64>;
        /// Presented translation in logical points for the single tracked retained layer on this
        /// `Drawn` frame; `None` when unavailable or undrawn.
        presented_translation: Option<rune_motion::Vec2>;
    }
}