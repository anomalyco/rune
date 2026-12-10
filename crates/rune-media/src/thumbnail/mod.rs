//! Pooled, GOP-batched video thumbnail strip extraction (`samples_at_timestamps`).
//!
//! Timeline filmstrips, take grids, and contact sheets routinely request dozens of thumbnails
//! across multiple video takes at once. Seeking and decoding each timestamp independently wastes
//! repeated keyframe seeks inside the same GOP and stalls multi-take grids.
//!
//! This module complements [`crate::Thumbnails`] and builds on [`crate::VideoFrame`],
//! [`crate::DisplayGeometry`], and [`crate::RationalTime`] with five composable pieces:
//!
//! 1. **Single-pass GOP batching ([`GopIndex`], [`GopBatchPlan`], [`plan_gop_batches`]):** groups
//!    unsorted or duplicate requested timestamps by enclosing keyframe/GOP range so a decoder seeks
//!    once per GOP and emits every requested frame in a single forward decode pass.
//! 2. **Aspect- and rotation-preserving thumbnail sizing ([`ThumbnailSizeSpec`],
//!    [`ThumbnailLayout`], [`resolve_thumbnail_layout`]):** computes downscaled upright thumbnail
//!    dimensions directly from [`crate::DisplayGeometry`] (clean-aperture crop, sample aspect
//!    ratio, and quarter-turn rotation/flip).
//! 3. **Bounded LRU strip cache ([`ThumbnailStripCache`], [`ThumbnailCacheBudget`]):** enforces
//!    entry-count and decoded CPU/GPU byte ceilings across take grids, filmstrips, and timeline
//!    clips, dropping evicted [`crate::VideoFrame`]s strictly outside locks.
//! 4. **Pluggable GOP decoder contract ([`GopDecoderSession`], [`GopDecoderFactory`]):** supports
//!    progressive keyframe-first preview callbacks followed by exact-frame delivery and mid-GOP
//!    cancellation polling.
//! 5. **Shared worker pool and generation cancellation ([`ThumbnailStripPool`],
//!    [`ThumbnailStripRequest`], [`StripScopeId`], [`StripCancelToken`]):** runs multi-take
//!    `samples_at_timestamps` batches across a bounded worker and idle-decoder pool, cancelling
//!    stale batches in O(1) on timeline zoom, scroll, or shot change.

mod batch;
mod cache;
mod decoder;
mod gop;
mod pool;
mod request;
mod sizing;

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod gop_tests;
#[cfg(test)]
mod pool_tests;
#[cfg(test)]
mod sizing_tests;

pub use cache::ThumbnailAssetId;
pub use cache::ThumbnailCacheBudget;
pub use cache::ThumbnailCacheInsert;
pub use cache::ThumbnailCacheKey;
pub use cache::ThumbnailCacheStats;
pub use cache::ThumbnailQuality;
pub use cache::ThumbnailSample;
pub use cache::ThumbnailStripCache;
pub use decoder::DecodedThumbnail;
pub use decoder::GopDecodeRequest;
pub use decoder::GopDecoderFactory;
pub use decoder::GopDecoderSession;
pub use gop::DEFAULT_FALLBACK_GOP_WINDOW;
pub use gop::GopBatch;
pub use gop::GopBatchPlan;
pub use gop::GopIndex;
pub use gop::GopRange;
pub use gop::KeyframeEntry;
pub use gop::TimestampTarget;
pub use gop::plan_gop_batches;
pub use batch::ThumbnailStripHandle;
pub use pool::ThumbnailStripPool;
pub use request::StripBatchStats;
pub use request::StripCancelToken;
pub use request::StripSampleCallback;
pub use request::StripSampleEvent;
pub use request::StripScopeId;
pub use request::ThumbnailPoolConfig;
pub use request::ThumbnailPoolStats;
pub use request::ThumbnailSlotState;
pub use request::ThumbnailStripRequest;
pub use sizing::DEFAULT_THUMBNAIL_MAX_SIDE;
pub use sizing::MAX_THUMBNAIL_DIMENSION;
pub use sizing::ThumbnailLayout;
pub use sizing::ThumbnailSizeMode;
pub use sizing::ThumbnailSizeSpec;
pub use sizing::resolve_thumbnail_layout;

use crate::clock::RationalTime;
use crate::frame::FrameError;
use std::fmt;

/// Error returned while planning, sizing, or decoding a thumbnail strip batch.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ThumbnailStripError {
    /// Requested target dimensions were zero or exceeded [`MAX_THUMBNAIL_DIMENSION`].
    InvalidTargetSize([u32; 2]),
    /// A requested timestamp was negative or otherwise invalid.
    InvalidTimestamp(RationalTime),
    /// The batch or its scope generation was cancelled before this slot settled.
    Cancelled,
    /// Opening a [`GopDecoderSession`] for the asset failed.
    DecoderOpenFailed(String),
    /// Decoding a GOP batch or target frame failed.
    DecodeFailed(String),
    /// Frame metadata or pixel plane validation failed.
    InvalidFrame(FrameError),
    /// The owning [`ThumbnailStripPool`] was shut down before decoding could run.
    PoolShutdown,
}

impl fmt::Display for ThumbnailStripError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTargetSize([w, h]) => write!(
                f,
                "thumbnail target size {w}x{h} must be within 1..={MAX_THUMBNAIL_DIMENSION}"
            ),
            Self::InvalidTimestamp(ts) => write!(f, "invalid thumbnail timestamp {ts}"),
            Self::Cancelled => f.write_str("thumbnail strip decode cancelled"),
            Self::DecoderOpenFailed(msg) => write!(f, "failed to open thumbnail decoder: {msg}"),
            Self::DecodeFailed(msg) => write!(f, "thumbnail decode failed: {msg}"),
            Self::InvalidFrame(err) => write!(f, "invalid thumbnail frame: {err}"),
            Self::PoolShutdown => f.write_str("thumbnail strip pool has shut down"),
        }
    }
}

impl std::error::Error for ThumbnailStripError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidFrame(err) => Some(err),
            _ => None,
        }
    }
}

impl From<FrameError> for ThumbnailStripError {
    fn from(err: FrameError) -> Self {
        Self::InvalidFrame(err)
    }
}

impl From<ThumbnailStripError> for String {
    fn from(err: ThumbnailStripError) -> Self {
        err.to_string()
    }
}