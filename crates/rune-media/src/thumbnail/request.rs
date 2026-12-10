//! Request builders, cancellation tokens, progressive delivery events, slot states, and pool
//! configuration for [`super::ThumbnailStripPool`].

use super::ThumbnailStripError;
use super::cache::{ThumbnailAssetId, ThumbnailCacheBudget, ThumbnailCacheStats, ThumbnailSample};
use super::gop::DEFAULT_FALLBACK_GOP_WINDOW;
use super::sizing::ThumbnailSizeSpec;
use crate::clock::RationalTime;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Logical cancellation scope (for example a single timeline clip, filmstrip view, or take-grid
/// row) whose monotonic generation can be bumped independently on scroll or zoom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StripScopeId(pub u64);

impl StripScopeId {
    /// Creates a [`StripScopeId`] from a raw `u64`.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the raw `u64` scope identifier.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for StripScopeId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

/// Lock-free cancellation token shared between [`super::ThumbnailStripPool`],
/// [`super::ThumbnailStripHandle`], and [`super::GopDecoderSession::decode_gop_batch`].
///
/// Polling [`Self::is_cancelled`] performs only atomic loads and observes explicit batch
/// cancellation, scope generation advances (timeline scroll/zoom), and global generation advances
/// (shot change or pool shutdown) immediately.
#[derive(Clone, Debug)]
pub struct StripCancelToken {
    batch_cancelled: Arc<AtomicBool>,
    global_gen: Arc<AtomicU64>,
    expected_global_gen: u64,
    scope_gen: Option<(Arc<AtomicU64>, u64)>,
}

impl StripCancelToken {
    pub(super) fn new(
        global_gen: Arc<AtomicU64>,
        expected_global_gen: u64,
        scope_gen: Option<(Arc<AtomicU64>, u64)>,
    ) -> Self {
        Self {
            batch_cancelled: Arc::new(AtomicBool::new(false)),
            global_gen,
            expected_global_gen,
            scope_gen,
        }
    }

    /// Creates a standalone token not attached to a pool (useful for direct decoder testing).
    #[must_use]
    pub fn new_detached() -> Self {
        Self::new(Arc::new(AtomicU64::new(0)), 0, None)
    }

    /// Explicitly marks this batch token cancelled.
    pub fn cancel(&self) {
        self.batch_cancelled.store(true, Ordering::Release);
    }

    /// Returns `true` if this batch was explicitly cancelled or superseded by a newer scope or
    /// global generation.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        if self.batch_cancelled.load(Ordering::Acquire) {
            return true;
        }
        if self.global_gen.load(Ordering::Acquire) != self.expected_global_gen {
            return true;
        }
        if let Some((ref scope_atomic, expected)) = self.scope_gen
            && scope_atomic.load(Ordering::Acquire) != expected
        {
            return true;
        }
        false
    }
}

/// Lifecycle state of one timestamp slot inside a [`super::ThumbnailStripHandle`].
///
/// State transitions are strictly monotonic: `Pending` -> `Preview` -> `Ready`, or
/// `Pending`/`Preview` -> `Failed`/`Cancelled`. A `Ready` slot is never downgraded.
#[derive(Clone, Debug)]
pub enum ThumbnailSlotState {
    /// Not yet decoded.
    Pending,
    /// Progressive keyframe or low-resolution preview landed; exact frame still decoding.
    Preview(ThumbnailSample),
    /// Final exact frame landed.
    Ready(ThumbnailSample),
    /// Decoding or validation failed for this slot.
    Failed(ThumbnailStripError),
    /// Batch or scope generation was cancelled before an exact frame landed.
    Cancelled,
}

impl ThumbnailSlotState {
    /// Returns `true` while no preview, exact frame, error, or cancellation has settled yet.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        matches!(self, Self::Pending)
    }

    /// Returns `true` when holding a progressive preview awaiting exact upgrade.
    #[must_use]
    pub const fn is_preview(&self) -> bool {
        matches!(self, Self::Preview(_))
    }

    /// Returns `true` when the final exact frame has landed.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    /// Returns `true` when this slot has reached a terminal state (`Ready`, `Failed`, or
    /// `Cancelled`).
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        matches!(self, Self::Ready(_) | Self::Failed(_) | Self::Cancelled)
    }

    /// Returns the best available [`ThumbnailSample`] (`Ready` or `Preview`) for immediate UI
    /// rendering.
    #[must_use]
    pub const fn sample(&self) -> Option<&ThumbnailSample> {
        match self {
            Self::Preview(sample) | Self::Ready(sample) => Some(sample),
            Self::Pending | Self::Failed(_) | Self::Cancelled => None,
        }
    }

    /// Returns the final [`super::ThumbnailQuality::Exact`] sample if ready.
    #[must_use]
    pub const fn exact_sample(&self) -> Option<&ThumbnailSample> {
        match self {
            Self::Ready(sample) => Some(sample),
            Self::Pending | Self::Preview(_) | Self::Failed(_) | Self::Cancelled => None,
        }
    }

    /// Returns the terminal error if this slot failed.
    #[must_use]
    pub const fn error(&self) -> Option<&ThumbnailStripError> {
        match self {
            Self::Failed(err) => Some(err),
            Self::Pending | Self::Preview(_) | Self::Ready(_) | Self::Cancelled => None,
        }
    }
}

/// Progressive event delivered to [`StripSampleCallback`] as strip slots populate or settle.
#[derive(Clone, Debug)]
pub enum StripSampleEvent {
    /// A progressive keyframe/low-res preview landed for `slot`.
    Preview {
        /// Original caller slot index.
        slot: usize,
        /// Progressive preview sample.
        sample: ThumbnailSample,
    },
    /// The final exact thumbnail landed for `slot`.
    Ready {
        /// Original caller slot index.
        slot: usize,
        /// Final exact sample.
        sample: ThumbnailSample,
    },
    /// Decoding or validation failed for `slot`.
    Failed {
        /// Original caller slot index.
        slot: usize,
        /// Error describing the failure.
        error: ThumbnailStripError,
    },
    /// `slot` was cancelled before an exact frame landed.
    Cancelled {
        /// Original caller slot index.
        slot: usize,
    },
    /// Every slot in the batch has settled.
    BatchFinished {
        /// Scope or global generation under which this batch ran.
        generation: u64,
        /// Number of slots settled as [`ThumbnailSlotState::Ready`].
        ready: usize,
        /// Number of slots settled as [`ThumbnailSlotState::Failed`].
        failed: usize,
        /// Number of slots settled as [`ThumbnailSlotState::Cancelled`].
        cancelled: usize,
    },
}

/// Thread-safe callback receiving progressive [`StripSampleEvent`] notifications off the lock.
pub type StripSampleCallback = Arc<dyn Fn(StripSampleEvent) + Send + Sync>;

/// Per-batch execution telemetry recorded on a [`super::ThumbnailStripHandle`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StripBatchStats {
    /// Total requested slots.
    pub total_slots: usize,
    /// Slots satisfied immediately from [`super::ThumbnailStripCache`] with an exact hit.
    pub cache_hits: usize,
    /// Slots populated immediately from [`super::ThumbnailStripCache`] with a progressive preview
    /// hit.
    pub preview_hits: usize,
    /// Number of single-pass GOP batches planned for uncached timestamps.
    pub gop_batches_planned: usize,
    /// Number of GOP batches executed by a decoder before completion or cancellation.
    pub gop_batches_decoded: usize,
    /// Redundant keyframe seeks eliminated by GOP batching.
    pub seeks_saved: usize,
    /// Number of exact frames produced by the decoder for this batch.
    pub frames_decoded: usize,
    /// Number of progressive preview deliveries applied to pending slots.
    pub previews_delivered: usize,
    /// Whether this batch ended due to cancellation.
    pub cancelled: bool,
}

/// Request builder passed to [`super::ThumbnailStripPool::samples_at_timestamps`].
#[derive(Clone)]
pub struct ThumbnailStripRequest {
    pub(super) asset_id: ThumbnailAssetId,
    pub(super) timestamps: Vec<RationalTime>,
    pub(super) size_spec: ThumbnailSizeSpec,
    pub(super) scope: Option<StripScopeId>,
    pub(super) replace_scope: bool,
    pub(super) progressive: Option<bool>,
    pub(super) priority: u32,
    pub(super) viewport_center: Option<RationalTime>,
    pub(super) on_sample: Option<StripSampleCallback>,
    pub(super) waker: Option<rune_core::Waker>,
}

impl fmt::Debug for ThumbnailStripRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailStripRequest")
            .field("asset_id", &self.asset_id)
            .field("timestamps_len", &self.timestamps.len())
            .field("size_spec", &self.size_spec)
            .field("scope", &self.scope)
            .field("replace_scope", &self.replace_scope)
            .field("progressive", &self.progressive)
            .field("priority", &self.priority)
            .field("viewport_center", &self.viewport_center)
            .field("has_callback", &self.on_sample.is_some())
            .field("has_waker", &self.waker.is_some())
            .finish()
    }
}

impl ThumbnailStripRequest {
    /// Creates an empty strip request for `asset_id` with default [`ThumbnailSizeSpec`].
    #[must_use]
    pub fn new(asset_id: ThumbnailAssetId) -> Self {
        Self {
            asset_id,
            timestamps: Vec::new(),
            size_spec: ThumbnailSizeSpec::default(),
            scope: None,
            replace_scope: false,
            progressive: None,
            priority: 0,
            viewport_center: None,
            on_sample: None,
            waker: None,
        }
    }

    /// Appends exact [`RationalTime`] timestamps to extract.
    #[must_use]
    pub fn timestamps(mut self, timestamps: impl IntoIterator<Item = RationalTime>) -> Self {
        self.timestamps.extend(timestamps);
        self
    }

    /// Appends one exact [`RationalTime`] timestamp to extract.
    #[must_use]
    pub fn at(mut self, pts: RationalTime) -> Self {
        self.timestamps.push(pts);
        self
    }

    /// Appends floating-point timestamps in seconds, quantizing finite values to exact
    /// microseconds. Negative or non-finite values are recorded as invalid timestamps.
    #[must_use]
    pub fn timestamps_secs(mut self, seconds: impl IntoIterator<Item = f64>) -> Self {
        self.timestamps.extend(seconds.into_iter().map(secs_to_rational));
        self
    }

    /// Appends one floating-point timestamp in seconds.
    #[must_use]
    pub fn at_secs(mut self, seconds: f64) -> Self {
        self.timestamps.push(secs_to_rational(seconds));
        self
    }

    /// Sets the target [`ThumbnailSizeSpec`].
    #[must_use]
    pub fn size_spec(mut self, size_spec: ThumbnailSizeSpec) -> Self {
        self.size_spec = size_spec;
        self
    }

    /// Shorthand for `size_spec(ThumbnailSizeSpec::fit_square(max_side))`.
    #[must_use]
    pub fn max_size(mut self, max_side: u32) -> Self {
        self.size_spec = ThumbnailSizeSpec::fit_square(max_side);
        self
    }

    /// Binds this request to `scope`'s current cancellation generation without cancelling prior
    /// batches in `scope`.
    #[must_use]
    pub fn scope(mut self, scope: StripScopeId) -> Self {
        self.scope = Some(scope);
        self.replace_scope = false;
        self
    }

    /// Binds this request to `scope` and atomically advances `scope`'s generation on submission,
    /// immediately cancelling all earlier strip requests for `scope` (for example on timeline
    /// scroll or zoom).
    #[must_use]
    pub fn replace_scope(mut self, scope: StripScopeId) -> Self {
        self.scope = Some(scope);
        self.replace_scope = true;
        self
    }

    /// Enables or disables progressive keyframe-first preview callbacks for this request.
    #[must_use]
    pub fn progressive(mut self, progressive: bool) -> Self {
        self.progressive = Some(progressive);
        self
    }

    /// Sets queue priority (higher values run ahead of lower-priority prefetch batches).
    #[must_use]
    pub fn priority(mut self, priority: u32) -> Self {
        self.priority = priority;
        self
    }

    /// Orders GOP batches closest to `viewport_center` first while preserving single-pass
    /// ascending forward decode within every GOP.
    #[must_use]
    pub fn viewport_center(mut self, center: RationalTime) -> Self {
        self.viewport_center = Some(center);
        self
    }

    /// Installs a progressive [`StripSampleCallback`] notified as previews, exact frames, errors,
    /// or cancellations arrive.
    #[must_use]
    pub fn on_sample(mut self, callback: StripSampleCallback) -> Self {
        self.on_sample = Some(callback);
        self
    }

    /// Installs a [`rune_core::Waker`] notified when samples land or the batch completes.
    #[must_use]
    pub fn waker(mut self, waker: rune_core::Waker) -> Self {
        self.waker = Some(waker);
        self
    }
}

fn secs_to_rational(seconds: f64) -> RationalTime {
    if !seconds.is_finite() || seconds < 0.0 {
        return RationalTime::from_secs(-1);
    }
    let micros = (seconds * 1_000_000.0).round();
    if !micros.is_finite() || micros < 0.0 || micros > (i64::MAX as f64) {
        return RationalTime::from_secs(-1);
    }
    RationalTime::from_micros(micros as i64)
}

/// Configuration for [`super::ThumbnailStripPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThumbnailPoolConfig {
    /// Maximum concurrent decoder workers (clamped to `>= 1`, default `4`).
    pub max_workers: usize,
    /// Shared LRU cache budget across all takes and strips.
    pub cache_budget: ThumbnailCacheBudget,
    /// Maximum idle [`super::GopDecoderSession`] handles kept warm for reuse across consecutive
    /// batches (default `8`; `0` disables decoder session pooling).
    pub max_idle_decoders: usize,
    /// Default setting for progressive keyframe-first preview delivery (`true` by default).
    pub progressive_keyframes: bool,
    /// Fallback GOP grouping window used when a decoder reports an empty [`super::GopIndex`].
    pub fallback_gop_window: RationalTime,
}

impl Default for ThumbnailPoolConfig {
    fn default() -> Self {
        Self {
            max_workers: 4,
            cache_budget: ThumbnailCacheBudget::default(),
            max_idle_decoders: 8,
            progressive_keyframes: true,
            fallback_gop_window: DEFAULT_FALLBACK_GOP_WINDOW,
        }
    }
}

impl ThumbnailPoolConfig {
    /// Creates a [`ThumbnailPoolConfig`] with default values.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets [`Self::max_workers`] (clamped to at least `1`).
    #[must_use]
    pub const fn with_max_workers(mut self, max_workers: usize) -> Self {
        self.max_workers = if max_workers == 0 { 1 } else { max_workers };
        self
    }

    /// Sets [`Self::cache_budget`].
    #[must_use]
    pub const fn with_cache_budget(mut self, cache_budget: ThumbnailCacheBudget) -> Self {
        self.cache_budget = cache_budget;
        self
    }

    /// Sets [`Self::max_idle_decoders`].
    #[must_use]
    pub const fn with_max_idle_decoders(mut self, max_idle_decoders: usize) -> Self {
        self.max_idle_decoders = max_idle_decoders;
        self
    }

    /// Sets [`Self::progressive_keyframes`].
    #[must_use]
    pub const fn with_progressive_keyframes(mut self, progressive_keyframes: bool) -> Self {
        self.progressive_keyframes = progressive_keyframes;
        self
    }

    /// Sets [`Self::fallback_gop_window`].
    #[must_use]
    pub const fn with_fallback_gop_window(mut self, fallback_gop_window: RationalTime) -> Self {
        self.fallback_gop_window = fallback_gop_window;
        self
    }
}

/// Point-in-time operational telemetry for [`super::ThumbnailStripPool`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThumbnailPoolStats {
    /// Currently active off-UI worker tasks.
    pub active_workers: usize,
    /// Batches currently waiting in the priority queue.
    pub queued_batches: usize,
    /// Warm idle decoder sessions parked in the pool.
    pub idle_decoders: usize,
    /// Current global generation counter.
    pub global_generation: u64,
    /// Cumulative `samples_at_timestamps` requests submitted.
    pub total_batches_submitted: u64,
    /// Cumulative batches finished without cancellation.
    pub total_batches_completed: u64,
    /// Cumulative batches cancelled before full completion.
    pub total_batches_cancelled: u64,
    /// Cumulative single-pass GOP batches executed across all workers.
    pub total_gop_batches_executed: u64,
    /// Cumulative redundant keyframe seeks eliminated by GOP batching.
    pub total_seeks_saved: u64,
    /// Snapshot of the shared [`super::ThumbnailStripCache`].
    pub cache: ThumbnailCacheStats,
}