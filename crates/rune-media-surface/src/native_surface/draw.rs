//! Per-draw native surface placement, sampling filter, and change-detection stamp.
//!
//! Generic definitions live in [`rune_image::place`] so `rune-render` can thread and inspect
//! surface draws without depending on `rune-media-surface`.

use super::NativeSurface;

#[doc(hidden)]
pub use rune_image::place::SurfaceStamp;
pub use rune_image::place::SURFACE_FLAG_INVERT;

/// Unclipped sentinel matching `rune_paint::NO_CLIP`.
#[cfg(test)]
pub(crate) const NO_CLIP: [f32; 4] = [-1e6, -1e6, 1e6, 1e6];

/// A node's video draw in painter order. Geometry is already in device pixels.
pub type SurfaceDraw = rune_image::place::SurfaceDraw<NativeSurface>;

impl rune_image::place::SurfaceRevision for NativeSurface {
    #[inline]
    fn surface_revision(&self) -> u64 {
        self.revision()
    }

    #[inline]
    fn has_latest_frame(&self) -> bool {
        self.state().latest.is_some()
    }
}
