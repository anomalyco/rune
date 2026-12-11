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
mod display;
mod handle;
mod ring;
mod ring_state;
mod warmup;

#[cfg(test)]
mod display_tests;
#[cfg(test)]
mod handle_tests;
#[cfg(test)]
mod ring_tests;

pub use display::CropRect;
pub use display::DisplayGeometry;
pub use display::Flip;
pub use display::MAX_FRAME_DIMENSION;
pub use display::Rotation;
pub use display::SampleAspect;
pub use handle::FrameMemory;
pub use handle::FrameStorageKind;
pub use handle::VideoFrame;
pub use handle::VideoFrameBuilder;
pub use handle::WeakVideoFrame;
pub(crate) use handle::FrameMeta;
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
pub use warmup::FrameRequest;
pub use warmup::NeighborWindow;
pub use warmup::ScrubDirection;
pub use warmup::TimelineClip;
pub use warmup::WarmupPlan;

use crate::native_surface::{Format, Orient};
use std::fmt;

/// Validation error returned when constructing [`DisplayGeometry`] or [`VideoFrame`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FrameError {
    /// Coded dimensions were zero or exceeded [`MAX_FRAME_DIMENSION`].
    InvalidCodedSize([u32; 2]),
    /// A 4:2:0 biplanar format (NV12 / P010) received odd coded dimensions.
    OddBiplanarDimensions {
        /// Biplanar pixel format requiring even width and height.
        format: Format,
        /// Rejected coded dimensions `[width, height]`.
        size: [u32; 2],
    },
    /// One of a [`ByteFrame`](crate::native_surface::ByteFrame)'s plane byte lengths did not match
    /// its format and coded dimensions.
    PlaneLengthMismatch {
        /// Plane index (`0` for RGB/luma, `1` for interleaved chroma).
        plane: usize,
        /// Expected byte length.
        expected: usize,
        /// Supplied byte length.
        actual: usize,
    },
    /// Display crop rectangle had zero size or extended outside `coded_size`.
    InvalidCrop {
        /// Rejected crop rectangle in coded buffer coordinates.
        crop: CropRect,
        /// Coded buffer dimensions `[width, height]`.
        coded_size: [u32; 2],
    },
    /// Sample aspect ratio numerator or denominator was zero.
    InvalidSampleAspect {
        /// Supplied numerator.
        num: u32,
        /// Supplied denominator.
        den: u32,
    },
    /// Orientation matrix was not one of the eight valid signed permutation matrices.
    InvalidOrient(Orient),
    /// Supplied [`DisplayGeometry`] coded size did not match the backing frame's coded size.
    CodedSizeMismatch {
        /// Coded dimensions of the backing buffer.
        frame_size: [u32; 2],
        /// Coded dimensions recorded in the supplied [`DisplayGeometry`].
        geometry_size: [u32; 2],
    },
    /// Platform GPU handle failed dimension, format, or color inspection.
    HandleInspectionFailed(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCodedSize([w, h]) => write!(
                f,
                "video frame coded dimensions {w}x{h} must be within 1..={MAX_FRAME_DIMENSION}"
            ),
            Self::OddBiplanarDimensions { format, size: [w, h] } => {
                write!(f, "{format:?} requires even coded dimensions, got {w}x{h}")
            }
            Self::PlaneLengthMismatch { plane, expected, actual } => {
                write!(f, "video plane {plane} length {actual} does not match expected {expected}")
            }
            Self::InvalidCrop { crop, coded_size: [cw, ch] } => write!(
                f,
                "display crop {}x{}+{}+{} is empty or extends outside coded {cw}x{ch}",
                crop.width, crop.height, crop.x, crop.y
            ),
            Self::InvalidSampleAspect { num, den } => {
                write!(f, "sample aspect ratio {num}:{den} must have non-zero numerator and denominator")
            }
            Self::InvalidOrient(orient) => {
                write!(f, "invalid video orientation matrix {:?}", orient.0)
            }
            Self::CodedSizeMismatch { frame_size: [fw, fh], geometry_size: [gw, gh] } => write!(
                f,
                "display geometry coded size {gw}x{gh} does not match frame buffer size {fw}x{fh}"
            ),
            Self::HandleInspectionFailed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<FrameError> for String {
    fn from(err: FrameError) -> Self {
        err.to_string()
    }
}