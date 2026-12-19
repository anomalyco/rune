//! Deterministic refcounted video frames and normalized display geometry sitting directly above
//! [`crate::native_surface::NativeSurface`].

mod display;
mod handle;

#[cfg(test)]
mod display_tests;
#[cfg(test)]
mod handle_tests;

pub use display::CropRect;
pub use display::DisplayGeometry;
pub use display::Flip;
pub use display::MAX_FRAME_DIMENSION;
pub use display::Rotation;
pub use display::SampleAspect;
pub use handle::FrameMemory;
pub(crate) use handle::FrameMeta;
pub use handle::FrameStorageKind;
pub use handle::StridedByteFrameView;
pub use handle::VideoFrame;
pub use handle::VideoFrameBuilder;
pub use handle::WeakVideoFrame;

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
            Self::OddBiplanarDimensions {
                format,
                size: [w, h],
            } => {
                write!(f, "{format:?} requires even coded dimensions, got {w}x{h}")
            }
            Self::PlaneLengthMismatch {
                plane,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "video plane {plane} length {actual} does not match expected {expected}"
                )
            }
            Self::InvalidCrop {
                crop,
                coded_size: [cw, ch],
            } => write!(
                f,
                "display crop {}x{}+{}+{} is empty or extends outside coded {cw}x{ch}",
                crop.width, crop.height, crop.x, crop.y
            ),
            Self::InvalidSampleAspect { num, den } => {
                write!(
                    f,
                    "sample aspect ratio {num}:{den} must have non-zero numerator and denominator"
                )
            }
            Self::InvalidOrient(orient) => {
                write!(f, "invalid video orientation matrix {:?}", orient.0)
            }
            Self::CodedSizeMismatch {
                frame_size: [fw, fh],
                geometry_size: [gw, gh],
            } => write!(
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
