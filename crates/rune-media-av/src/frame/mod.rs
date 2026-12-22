//! Deterministic refcounted video frames, normalized display geometry, and bounded
//! ring-buffered scrubbing caches with backpressure and multi-shot neighbor pre-warming.
//!
//! High-resolution video scrubbing (1080p ~8 MiB/frame, 4K ~24–32 MiB/frame) needs three
//! composable guarantees that sit directly above [`crate::native_surface::NativeSurface`] and
//! alongside [`crate::clock::FrameClock`]:
//!
//! 1. **Deterministic refcounted ownership ([`VideoFrame`], [`WeakVideoFrame`]):** cheap `Arc`
//!    clones share CPU (`ByteFrame`) or GPU (`GpuFrame`) storage across worker threads, ring
//!    caches, and multiple [`NativeSurface`](crate::NativeSurface) viewports. An optional
//!    one-shot `on_release` / pool-return hook runs strictly once after the backing buffer drops
//!    when the last strong reference (including any in-flight GPU submission) goes away.
//! 2. **Display metadata normalization ([`DisplayGeometry`], [`CropRect`], [`SampleAspect`],
//!    [`Rotation`], [`Flip`]):** coded macroblock dimensions (such as `1920x1088`), clean
//!    aperture crop rectangles, non-square sample aspect ratios (SAR), and stream rotation/flip
//!    metadata are validated and normalized once at frame creation/import and applied without
//!    copying pixels in the renderer.
//! 3. **Bounded scrubbing ring & neighbor pre-warming ([`FrameRingCache`], [`FrameBudget`],
//!    [`DecodeTicket`], [`WarmupPlan`]):** enforces hard frame-count and CPU/GPU byte ceilings,
//!    applies backpressure when decode queues fill, cancels stale in-flight decode tickets on
//!    seek or eviction, and plans prioritized lookahead frames and warm decoder streams across
//!    timeline cut boundaries.

mod budget;
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    all(target_os = "windows", feature = "windows-media"),
    test
))]
pub(crate) mod plane_pool;
mod ring;
mod ring_state;
mod warmup;

#[cfg(test)]
mod ring_tests;

pub use budget::AcquireOutcome;
pub use budget::BackpressureReason;
pub use budget::CacheStats;
pub use budget::CancelToken;
pub use budget::CompleteOutcome;
pub use budget::DecodePriority;
pub use budget::FrameBudget;
pub use budget::FrameKey;
pub use budget::InsertOutcome;
pub use ring::DecodeTicket;
pub use ring::FrameRingCache;
pub use rune_media_surface::frame::{
    CropRect, DisplayGeometry, Flip, FrameError, FrameMemory, FrameStorageKind,
    MAX_FRAME_DIMENSION, Rotation, SampleAspect, StridedByteFrameView, VideoFrame,
    VideoFrameBuilder, WeakVideoFrame,
};
pub use warmup::FrameRequest;
pub use warmup::NeighborWindow;
pub use warmup::ScrubDirection;
pub use warmup::TimelineClip;
pub use warmup::WarmupPlan;

#[cfg(test)]
mod plane_pool_tests;
