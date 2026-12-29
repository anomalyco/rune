//! Optional per-draw GPU replacement frame hook for [`super::SurfaceRenderer`].
//!
//! Lets higher-level playback hosts (such as `rune-media-av`'s `Player` grading chain) substitute
//! a pre-rendered, upright, single-plane RGB GPU texture while keeping the underlying decoded
//! [`ImportedSurface`] retained for producer fences, release callbacks, and frame-timing reports.

use super::super::{ColorInfo, Format, NativeSurface};
use super::ImportedSurface;

/// Pre-rendered GPU replacement frame sampled in place of a surface's raw imported planes.
#[doc(hidden)]
#[derive(Clone)]
pub struct SurfaceFrameOverride {
    /// Single-plane RGB GPU texture holding the upright, cropped, already-mirrored frame.
    pub texture: rune_gpu::Texture,
    /// Pixel dimensions `[width, height]` of `texture`.
    pub size: [u32; 2],
    /// Pixel format of `texture` (single-plane RGB, typically [`Format::Rgba16Float`]).
    pub format: Format,
    /// Color metadata describing `texture`'s contents.
    pub color: ColorInfo,
    /// Optional HDR peak luminance in nits (used when `color.transfer` is PQ or HLG).
    pub hdr_peak_nits: Option<f32>,
    /// Whether `texture`'s RGB channels are already premultiplied by alpha.
    pub premultiplied_alpha: bool,
}

/// Callback invoked during [`super::SurfaceRenderer::prepare_with_overrides`] for each imported
/// surface draw. Returning `None` presents the raw imported frame unchanged.
#[doc(hidden)]
pub type SurfaceOverrideFn<'a> =
    dyn FnMut(&NativeSurface, &ImportedSurface) -> Option<SurfaceFrameOverride> + 'a;

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
pub(super) struct SampledMeta {
    pub(super) upright: [u32; 2],
    pub(super) square_sar: bool,
    pub(super) crop_size: [f32; 2],
    pub(super) crop_px: [f32; 4],
    pub(super) format: Format,
    pub(super) color: ColorInfo,
    pub(super) hdr_peak_nits: Option<f32>,
    pub(super) premultiplied_alpha: bool,
    pub(super) orient: [f32; 4],
    pub(super) mirrored: bool,
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
impl SampledMeta {
    #[inline]
    pub(super) fn resolve(
        frame: &super::super::Frame,
        mirrored: bool,
        ov: Option<&SurfaceFrameOverride>,
    ) -> Self {
        if let Some(ov) = ov {
            let w = ov.size[0] as f32;
            let h = ov.size[1] as f32;
            return Self {
                upright: ov.size,
                square_sar: true,
                crop_size: [w, h],
                crop_px: [0.0, 0.0, w, h],
                format: ov.format,
                color: ov.color,
                hdr_peak_nits: ov.hdr_peak_nits,
                premultiplied_alpha: ov.premultiplied_alpha,
                orient: super::super::Orient::UP.0.map(f32::from),
                mirrored: false,
            };
        }
        let display = frame.meta.display;
        let crop = display.crop();
        Self {
            upright: display.display_size(),
            square_sar: display.sample_aspect().is_square(),
            crop_size: [crop.width as f32, crop.height as f32],
            crop_px: display.crop_pixel_rect(),
            format: frame.format,
            color: frame.color,
            hdr_peak_nits: frame.hdr_peak_nits,
            premultiplied_alpha: frame.premultiplied_alpha,
            orient: frame.orient.0.map(f32::from),
            mirrored,
        }
    }
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-surface"))]
#[inline]
pub(super) fn textures_changed(
    prev_imp: &std::sync::Arc<super::Imported>,
    prev_ov: Option<&rune_gpu::Texture>,
    next_imp: &std::sync::Arc<super::Imported>,
    next_ov: Option<&rune_gpu::Texture>,
) -> bool {
    match (prev_ov, next_ov) {
        (Some(a), Some(b)) => a != b,
        (None, None) => {
            !std::sync::Arc::ptr_eq(prev_imp, next_imp) && prev_imp.textures != next_imp.textures
        }
        _ => true,
    }
}
