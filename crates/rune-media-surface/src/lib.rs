//! Zero-copy native video surfaces, refcounted frame handles, display geometry, and rational time
//! primitives for Rune. Apps normally reach these types through `rune`, which re-exports them.

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

pub mod clock;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface", test))]
mod dxbc_archive;
#[cfg(test)]
mod dxbc_archive_tests;
pub mod frame;
pub mod native_surface;

#[doc(hidden)]
#[inline]
pub fn register_wgsl_compiler() {
    #[cfg(feature = "wgsl-compiler")]
    rune_wgsl_gpu::install();
}

pub use clock::AudioPosition;
pub use clock::FrameIndex;
pub use clock::FrameRate;
pub use clock::RationalTime;
pub use frame::CropRect;
pub use frame::DisplayGeometry;
pub use frame::Flip;
pub use frame::FrameError;
pub use frame::FrameMemory;
pub use frame::FrameStorageKind;
pub use frame::MAX_FRAME_DIMENSION;
pub use frame::Rotation;
pub use frame::SampleAspect;
pub use frame::StridedByteFrameView;
pub use frame::VideoFrame;
pub use frame::VideoFrameBuilder;
pub use frame::WeakVideoFrame;
pub use native_surface::NativeSurface;
pub use native_surface::NativeSurfaceId;
pub use native_surface::SampledSurfaceFrame;
pub use native_surface::SurfaceFit;
pub use native_surface::SurfacePlace;
