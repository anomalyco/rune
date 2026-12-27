//! Isolated subtree-capture payload carrying native-surface draws and renderer-side surface
//! isolation for GPU subtree readback.

use std::ops::{Deref, DerefMut};

#[cfg(feature = "media")]
use rune_image::pixels::ImageAtlas;
#[cfg(all(feature = "media", not(target_arch = "wasm32")))]
use rune_image::pixels::Pixels;
#[cfg(feature = "media")]
use rune_image::place::SurfaceDraw;
#[cfg(feature = "media")]
use rune_paint::atlas::GlyphAtlas;

#[cfg(feature = "media")]
use super::{PaintSlices, PrepareSurfaces, ScaledSurface, SubtreeCapture};
#[cfg(feature = "media")]
use crate::Renderer;

/// Isolated [`rune_paint::SubtreeCapture`] paired with the subtree's own origin-translated
/// native-surface and video draws in painter order.
#[derive(Clone)]
#[doc(hidden)]
pub struct SubtreePaint<S = (), D = crate::PaintSurfaceDraw> {
    pub paint: rune_paint::SubtreeCapture<S>,
    pub surfaces: Vec<D>,
}

impl<S, D> Deref for SubtreePaint<S, D> {
    type Target = rune_paint::SubtreeCapture<S>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.paint
    }
}

impl<S, D> DerefMut for SubtreePaint<S, D> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.paint
    }
}

#[cfg(feature = "media")]
pub(super) enum SavedSubtreeSurfaces {
    /// Capture contained no surfaces; the live window's surface renderer was temporarily detached
    /// so none of its draws leak into the capture and its cached state stays intact.
    Detached(Option<Box<dyn crate::surface_hooks::SurfaceRendererBackend>>),
    /// Capture prepared its own surfaces on `self.surfaces`; restore target format and EDR
    /// headroom once the capture is submitted (caller restores `srgb_blend` first).
    Prepared,
}

#[cfg(feature = "media")]
impl Renderer {
    fn sync_surface_occlusion(&mut self) {
        let occ_before = self.uploads.occlusion.heap_bytes();
        self.uploads.occlusion.sync_surfaces(self.surfaces.as_deref());
        if self.uploads.occlusion.heap_bytes() != occ_before {
            self.uploads.sync_gauge();
        }
    }

    pub(super) fn enter_subtree_surfaces(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        prepare_surfaces: PrepareSurfaces<'_>,
    ) -> SavedSubtreeSurfaces {
        match prepare_surfaces {
            None => {
                let saved = self.surfaces.take();
                if saved.is_some() {
                    self.sync_surface_occlusion();
                }
                SavedSubtreeSurfaces::Detached(saved)
            }
            Some(prepare) => {
                // Offscreen captures have no DirectComposition underlay behind them; the next live
                // Windows frame re-applies `set_punched_surfaces` before `prepare_surfaces`.
                #[cfg(target_os = "windows")]
                self.set_punched_surfaces(Vec::new());
                prepare(self, device, queue);
                SavedSubtreeSurfaces::Prepared
            }
        }
    }

    pub(super) fn leave_subtree_surfaces(&mut self, saved: SavedSubtreeSurfaces) {
        match saved {
            SavedSubtreeSurfaces::Detached(saved) => {
                if saved.is_some() {
                    self.surfaces = saved;
                    self.sync_surface_occlusion();
                }
            }
            SavedSubtreeSurfaces::Prepared => {
                if let Some(s) = &mut self.surfaces {
                    s.set_target_format(self.format);
                    s.set_edr_headroom(crate::upload::surfaces::edr_headroom_for_target(
                        self.format,
                        self.srgb_blend,
                        self.uploads.edr_headroom,
                    ));
                }
            }
        }
    }

    /// Like [`Self::render_subtree_to_readback`], also preparing `surfaces` (already translated to
    /// the capture's origin) for `target_format` in place of any live window surfaces.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn render_subtree_to_readback_with_surfaces<S, D: ScaledSurface>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut ImageAtlas,
        atlas: &mut dyn GlyphAtlas,
        capture: &SubtreeCapture<S>,
        surfaces: &[SurfaceDraw<D>],
        target_format: rune_gpu::TextureFormat,
    ) -> rune_staging::Readback {
        let slices = PaintSlices::from_subtree(capture);
        if surfaces.is_empty() {
            return self.render_subtree_to_readback_inner(
                device, queue, images, atlas, &slices, target_format, None,
            );
        }
        let max_dim = self.max_texture_dim().max(1);
        let viewport = (slices.size.0.clamp(1, max_dim), slices.size.1.clamp(1, max_dim));
        let srgb_blend = slices.srgb_blend;
        let wait = surfaces.iter().any(|d| d.surface.has_latest_frame());
        let mut prepare = |r: &mut Self, d: &rune_gpu::Device, q: &rune_gpu::Queue| {
            r.prepare_surfaces_for_format_generic(
                d, q, surfaces, viewport, target_format, srgb_blend, r.uploads.edr_headroom, wait,
            );
        };
        self.render_subtree_to_readback_inner(
            device, queue, images, atlas, &slices, target_format, Some(&mut prepare),
        )
    }

    /// Like [`Self::capture_prepared_subtree_pixels`], also preparing `surfaces` (already
    /// translated to the capture's origin) in place of any live window surfaces.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn capture_prepared_subtree_pixels_with_surfaces<S, D: ScaledSurface>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut ImageAtlas,
        atlas: &mut dyn GlyphAtlas,
        capture: &SubtreeCapture<S>,
        surfaces: &[SurfaceDraw<D>],
    ) -> Result<Pixels, String> {
        let slices = PaintSlices::from_subtree(capture);
        if surfaces.is_empty() {
            return self.capture_prepared_subtree_pixels_inner(
                device, queue, images, atlas, &slices, None,
            );
        }
        let target_format = self.subtree_target_format(slices.srgb_blend);
        let viewport = slices.size;
        let srgb_blend = slices.srgb_blend;
        let wait = surfaces.iter().any(|d| d.surface.has_latest_frame());
        let mut prepare = |r: &mut Self, d: &rune_gpu::Device, q: &rune_gpu::Queue| {
            r.prepare_surfaces_for_format_generic(
                d, q, surfaces, viewport, target_format, srgb_blend, r.uploads.edr_headroom, wait,
            );
        };
        self.capture_prepared_subtree_pixels_inner(
            device, queue, images, atlas, &slices, Some(&mut prepare),
        )
    }
}
