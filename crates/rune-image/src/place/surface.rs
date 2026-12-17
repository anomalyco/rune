//! Generic per-draw surface placement descriptor, change-detection stamp, and GPU import residency
//! snapshot shared across `rune-image`, `rune-media`, and `rune-render`.
//!
//! Keeping these value types in `rune-image` lets `rune-render` store, translate, fold, and pass
//! surface draws through type-erased backend hooks without depending on `rune-media`.

#![forbid(unsafe_code)]

use std::any::Any;

use super::{ImageFilter, SurfaceFit, SurfacePlace};

/// Unclipped sentinel matching `rune_paint::NO_CLIP`.
const NO_CLIP: [f32; 4] = [-1e6, -1e6, 1e6, 1e6];

/// Color-flag bit in `video.wgsl` (`u.color.y`) requesting sRGB-space colour pre-inversion to
/// cancel system Smart Invert, matching `rune_paint::shader_consts::IMAGE_FLAG_INVERT`.
pub const SURFACE_FLAG_INVERT: u32 = 64;

/// Revision and frame-presence metadata exposed by a concrete surface handle (such as
/// `rune_media::native_surface::NativeSurface`) without pulling `rune-media` into `rune-render`.
#[doc(hidden)]
pub trait SurfaceRevision: Any + Clone + Send + Sync + 'static {
    /// Monotonic revision of the picture this surface shows, bumped whenever what draws changes.
    fn surface_revision(&self) -> u64;

    /// Returns `true` when the surface currently holds a latest pushed frame ready to prepare.
    fn has_latest_frame(&self) -> bool;
}

/// Logical GPU residency snapshot for imported native-surface textures and idle copy pools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportResidency {
    /// Total logical texel bytes across live imports, pending submits, and idle copy pools.
    pub allocated_bytes: u64,
    /// Bytes actively backing imported frames (`used_bytes <= allocated_bytes`).
    pub used_bytes: u64,
    /// Bytes pinned by current-frame cached/drawn imports.
    pub pinned_bytes: u64,
    /// Bytes in stale cached imports or unleased copy-pool slots reclaimable on prune/clear.
    pub evictable_bytes: u64,
    /// Bytes in imports awaiting GPU submission/completion fences.
    pub in_flight_bytes: u64,
    /// Distinct GPU texture plane allocations counted.
    pub allocations: u32,
}

/// A node's video or native-surface draw in painter order. Geometry is already in device pixels.
#[derive(Clone, Debug)]
pub struct SurfaceDraw<S> {
    pub surface: S,
    pub fit: SurfaceFit,
    /// Anchor and 1:1 unscaled placement inside `rect` ([`SurfacePlace::CENTRED`] by default).
    pub place: SurfacePlace,
    /// Sampling filter used when scaling the surface ([`ImageFilter::Linear`] by default).
    pub filter: ImageFilter,
    pub before_instance: u32,
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub clip: [f32; 4],
    /// Packed as `render::Instance::fade`.
    pub fade: [u32; 4],
    pub opacity: f32,
}

/// Snapshot of what one [`SurfaceDraw`] draws and where, used by windows to skip unchanged
/// timer frames without keeping the drawn frame alive.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceStamp {
    revision: u64,
    place: SurfacePlace,
    filter: ImageFilter,
    fit: SurfaceFit,
    before_instance: u32,
    rect: [u32; 4],
    radii: [u32; 4],
    clip: [u32; 4],
    fade: [u32; 4],
    opacity: u32,
}

impl<S> SurfaceDraw<S> {
    /// Creates a draw for `surface` covering `rect` (in device pixels) with default placement
    /// ([`SurfaceFit::Fit`], [`SurfacePlace::CENTRED`]), [`ImageFilter::Linear`] sampling,
    /// `before_instance: 0`, zero radii/fade, unclipped bounds, and full opacity (`1.0`).
    pub const fn new(surface: S, rect: [f32; 4]) -> Self {
        Self {
            surface,
            fit: SurfaceFit::Fit,
            place: SurfacePlace::CENTRED,
            filter: ImageFilter::Linear,
            before_instance: 0,
            rect,
            radii: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
            opacity: 1.0,
        }
    }

    /// Sets anchor and 1:1 unscaled placement for this draw ([`SurfacePlace::CENTRED`] by default).
    pub const fn with_place(mut self, place: SurfacePlace) -> Self {
        self.place = place;
        self
    }

    /// Sets how this draw samples the surface when scaled ([`ImageFilter::Linear`] by default).
    pub const fn with_image_filter(mut self, filter: ImageFilter) -> Self {
        self.filter = filter;
        self
    }

    /// How this draw samples the surface when scaled ([`ImageFilter::Linear`] by default).
    pub const fn image_filter(&self) -> ImageFilter {
        self.filter
    }

    /// Sets whether this draw pre-inverts its sampled RGB channels to cancel system Smart Invert
    /// (`El::ignores_invert_colors`). Stored in the sign bit of `opacity` so `SurfaceDraw` keeps
    /// its 88-byte literal layout; `SurfaceRenderer` decodes `opacity.abs()` as alpha and sets
    /// [`SURFACE_FLAG_INVERT`] (bit 64) in `video.wgsl`.
    #[inline]
    pub const fn with_invert_colors(mut self, invert: bool) -> Self {
        let mag = self.opacity.abs();
        self.opacity = if invert { -mag } else { mag };
        self
    }

    /// Whether this draw pre-inverts its sampled RGB channels to cancel system Smart Invert.
    #[inline]
    pub const fn invert_colors(&self) -> bool {
        self.opacity.is_sign_negative()
    }
}

impl<S: SurfaceRevision> SurfaceDraw<S> {
    #[doc(hidden)]
    pub fn stamp(&self) -> SurfaceStamp {
        SurfaceStamp {
            revision: self.surface.surface_revision(),
            place: self.place,
            filter: self.filter,
            fit: self.fit,
            before_instance: self.before_instance,
            rect: self.rect.map(f32::to_bits),
            radii: self.radii.map(f32::to_bits),
            clip: self.clip.map(f32::to_bits),
            fade: self.fade,
            opacity: self.opacity.to_bits(),
        }
    }
}
