//! Per-draw native surface placement, sampling filter, and change-detection stamp.

use super::{ImageFilter, NativeSurface, SurfaceFit, SurfacePlace};

/// Unclipped sentinel matching `rune_paint::NO_CLIP`.
pub(crate) const NO_CLIP: [f32; 4] = [-1e6, -1e6, 1e6, 1e6];

/// Color-flag bit in `video.wgsl` (`u.color.y`) requesting sRGB-space colour pre-inversion to
/// cancel system Smart Invert, matching `rune_paint::shader_consts::IMAGE_FLAG_INVERT`.
pub const SURFACE_FLAG_INVERT: u32 = 64;

/// A node's video draw in painter order. Geometry is already in device pixels.
#[derive(Clone, Debug)]
pub struct SurfaceDraw {
    pub surface: NativeSurface,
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

impl SurfaceStamp {
    /// Whether `self` and `other` have identical placement, clipping, opacity and painter anchor,
    /// ignoring the pushed frame `revision` (used when a hardware-layered video updates its
    /// backing surface directly without redrawing the window).
    #[inline]
    pub fn same_ignoring_revision(&self, other: &Self) -> bool {
        Self { revision: 0, ..*self } == Self { revision: 0, ..*other }
    }

    #[inline]
    pub fn with_revision(self, revision: u64) -> Self {
        Self { revision, ..self }
    }
}

impl SurfaceDraw {
    /// Creates a draw for `surface` covering `rect` (in device pixels) with default placement
    /// ([`SurfaceFit::Fit`], [`SurfacePlace::CENTRED`]), [`ImageFilter::Linear`] sampling,
    /// `before_instance: 0`, zero radii/fade, unclipped bounds, and full opacity (`1.0`).
    pub const fn new(surface: NativeSurface, rect: [f32; 4]) -> Self {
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

    #[doc(hidden)]
    pub fn stamp(&self) -> SurfaceStamp {
        SurfaceStamp {
            revision: self.surface.revision(),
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
