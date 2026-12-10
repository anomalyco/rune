//! Frame cache keys, hard memory/concurrency budgets, decode priorities, cancellation tokens, and
//! cache statistics shared by [`super::FrameRingCache`].

use super::handle::{FrameMemory, VideoFrame};
use crate::clock::FrameIndex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Identifies a single decoded frame within a specific stream or clip on a timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrameKey {
    /// Caller-assigned clip / shot / decoder stream identifier.
    pub stream_id: u64,
    /// Exact integer frame index within `stream_id`.
    pub frame: FrameIndex,
}

impl FrameKey {
    /// Creates a [`FrameKey`] from a stream identifier and [`FrameIndex`].
    #[must_use]
    pub const fn new(stream_id: u64, frame: FrameIndex) -> Self {
        Self { stream_id, frame }
    }

    /// Creates a [`FrameKey`] from a raw signed integer frame index.
    #[must_use]
    pub const fn from_raw(stream_id: u64, frame: i64) -> Self {
        Self { stream_id, frame: FrameIndex::new(frame) }
    }
}

/// Hard memory, frame-count, and decode-concurrency ceilings enforced by
/// [`super::FrameRingCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameBudget {
    /// Maximum number of resident decoded frames kept in the ring buffer (for example `8..=16`).
    pub max_frames: usize,
    /// Maximum total resident bytes (`cpu_bytes + gpu_bytes`). `0` disables the total byte cap.
    pub max_bytes: u64,
    /// Optional separate ceiling on resident GPU bytes. `0` disables the separate GPU cap.
    pub max_gpu_bytes: u64,
    /// Optional separate ceiling on resident CPU bytes. `0` disables the separate CPU cap.
    pub max_cpu_bytes: u64,
    /// Maximum concurrent in-flight decode tickets admitted before backpressure triggers.
    pub max_in_flight: usize,
}

impl Default for FrameBudget {
    fn default() -> Self {
        Self {
            max_frames: 12,
            max_bytes: 256 * 1024 * 1024,
            max_gpu_bytes: 0,
            max_cpu_bytes: 0,
            max_in_flight: 4,
        }
    }
}

impl FrameBudget {
    /// Creates a budget with `max_frames`, `max_bytes`, and `max_in_flight = 4`.
    #[must_use]
    pub const fn new(max_frames: usize, max_bytes: u64) -> Self {
        Self {
            max_frames,
            max_bytes,
            max_gpu_bytes: 0,
            max_cpu_bytes: 0,
            max_in_flight: 4,
        }
    }

    /// Preset tuned for 1080p scrubbing (~8 MiB/frame BGRA, 16-frame ring, 160 MiB cap).
    #[must_use]
    pub const fn hd_1080p() -> Self {
        Self {
            max_frames: 16,
            max_bytes: 160 * 1024 * 1024,
            max_gpu_bytes: 0,
            max_cpu_bytes: 0,
            max_in_flight: 4,
        }
    }

    /// Preset tuned for 4K scrubbing (~24–32 MiB/frame, 8-frame ring, 256 MiB cap).
    #[must_use]
    pub const fn uhd_4k() -> Self {
        Self {
            max_frames: 8,
            max_bytes: 256 * 1024 * 1024,
            max_gpu_bytes: 0,
            max_cpu_bytes: 0,
            max_in_flight: 3,
        }
    }

    /// Sets [`Self::max_frames`].
    #[must_use]
    pub const fn with_max_frames(mut self, max_frames: usize) -> Self {
        self.max_frames = max_frames;
        self
    }

    /// Sets [`Self::max_bytes`].
    #[must_use]
    pub const fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Sets [`Self::max_gpu_bytes`].
    #[must_use]
    pub const fn with_max_gpu_bytes(mut self, max_gpu_bytes: u64) -> Self {
        self.max_gpu_bytes = max_gpu_bytes;
        self
    }

    /// Sets [`Self::max_cpu_bytes`].
    #[must_use]
    pub const fn with_max_cpu_bytes(mut self, max_cpu_bytes: u64) -> Self {
        self.max_cpu_bytes = max_cpu_bytes;
        self
    }

    /// Sets [`Self::max_in_flight`].
    #[must_use]
    pub const fn with_max_in_flight(mut self, max_in_flight: usize) -> Self {
        self.max_in_flight = max_in_flight;
        self
    }

    pub(crate) const fn allows_memory(&self, mem: FrameMemory) -> bool {
        if self.max_bytes > 0 && mem.total_bytes() > self.max_bytes {
            return false;
        }
        if self.max_gpu_bytes > 0 && mem.gpu_bytes > self.max_gpu_bytes {
            return false;
        }
        if self.max_cpu_bytes > 0 && mem.cpu_bytes > self.max_cpu_bytes {
            return false;
        }
        true
    }
}

/// Priority assigned to a decode request in the scrubbing window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DecodePriority {
    /// Frame across a nearby cut boundary in an adjacent clip.
    CutNeighbor = 0,
    /// Neighboring frame within the active clip's scrub window.
    Neighbor = 1,
    /// Exact frame currently under the playhead.
    Playhead = 2,
}

/// Lock-free cancellation flag shared between [`super::FrameRingCache`] and a decoder worker.
///
/// Workers poll [`Self::is_cancelled`] between demux, decode, and upload stages so stale seeks
/// abort promptly instead of wasting decoder throughput or GPU memory.
#[derive(Clone, Debug)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    pub(super) fn new() -> Self {
        Self { flag: Arc::new(AtomicBool::new(false)) }
    }

    /// Returns `true` once the owning [`super::FrameRingCache`] cancelled this decode request (due
    /// to a seek, stream eviction, budget change, preemption, or cache clear).
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    pub(super) fn cancel(&self) -> bool {
        !self.flag.swap(true, Ordering::AcqRel)
    }
}

/// Reason [`super::FrameRingCache::acquire_decode`] applied backpressure instead of admitting a
/// decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BackpressureReason {
    /// Active in-flight decode count reached [`FrameBudget::max_in_flight`].
    InFlightFull,
    /// Admitting this decode would exceed [`FrameBudget::max_bytes`], `max_gpu_bytes`, or
    /// `max_cpu_bytes`.
    MemoryBudgetFull,
    /// Either [`FrameBudget::max_frames`] or [`FrameBudget::max_in_flight`] is zero.
    BudgetDisabled,
}

/// Outcome of requesting a decode permit via [`super::FrameRingCache::acquire_decode`].
#[derive(Debug)]
pub enum AcquireOutcome {
    /// Decode admitted; drop the ticket on abort or pass it to
    /// [`super::FrameRingCache::complete_decode`].
    Admitted(super::ring::DecodeTicket),
    /// Frame was already resident in the cache (LRU recency updated).
    AlreadyCached(VideoFrame),
    /// An uncancelled decode for this exact [`FrameKey`] is already in flight.
    AlreadyInFlight,
    /// Decode queue or memory budget is saturated; caller should wait/throttle.
    Backpressured(BackpressureReason),
}

/// Outcome of inserting a frame directly via [`super::FrameRingCache::insert`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertOutcome {
    /// Frame was stored in the cache after evicting `evicted` older entries.
    Cached {
        /// Number of older cached entries evicted to stay within [`FrameBudget`].
        evicted: usize,
    },
    /// Frame alone exceeded [`FrameBudget`] (or `max_frames == 0`) and was dropped immediately.
    RejectedOverBudget,
}

/// Outcome of committing a decoded frame via [`super::FrameRingCache::complete_decode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompleteOutcome {
    /// Frame was stored in the cache after evicting `evicted` older entries.
    Cached {
        /// Number of older cached entries evicted to stay within [`FrameBudget`].
        evicted: usize,
    },
    /// Ticket was cancelled before completion; frame was dropped immediately without polluting the
    /// ring buffer.
    DiscardedCancelled,
    /// Decoded frame's actual memory footprint exceeded [`FrameBudget`]; frame was dropped.
    RejectedOverBudget,
}

/// Point-in-time residency and backpressure metrics for [`super::FrameRingCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Number of currently resident frames.
    pub resident_frames: usize,
    /// Resident CPU and GPU bytes across all cached frames.
    pub resident_memory: FrameMemory,
    /// Number of currently outstanding [`super::DecodeTicket`]s (including cancelled tickets not
    /// yet dropped by their worker).
    pub in_flight: usize,
    /// Number of in-flight tickets that have not been cancelled.
    pub active_in_flight: usize,
    /// Estimated CPU and GPU bytes reserved by outstanding [`super::DecodeTicket`]s.
    pub reserved_memory: FrameMemory,
    /// Current monotonic scrub/seek generation.
    pub generation: u64,
    /// Cumulative cache hits (`get` and `acquire_decode` hits).
    pub hits: u64,
    /// Cumulative cache misses (`get` misses).
    pub misses: u64,
    /// Cumulative resident frames evicted to enforce [`FrameBudget`].
    pub evictions: u64,
    /// Cumulative in-flight decode tickets cancelled due to seek, eviction, preemption, or clear.
    pub cancellations: u64,
    /// Cumulative decode requests rejected due to backpressure.
    pub backpressure_rejections: u64,
    /// Cumulative completed decodes discarded because their ticket was cancelled before landing.
    pub discarded_stale: u64,
}