//! Configuring a new GPU surface and building the renderer that draws into it, shared by a
//! window's first surface, its replacement after a lost device, its same-device recreation, and
//! an overlay's surface.

use crate::render::{Gpu, Renderer, SurfaceSetupError};

use super::{
    WideColorBlend, blend_target, configure_checked, effective_srgb_blend_for_config,
    surface_config_with_blend,
};

/// What a host asks of every surface it configures and the renderer that draws into it.
#[derive(Clone, Copy)]
pub(crate) struct SurfaceParams<'a> {
    pub(crate) srgb_blend: bool,
    /// The host gates each present on a compositor frame callback (Wayland).
    pub(crate) frame_callback_paced: bool,
    pub(crate) wide_color: bool,
    pub(crate) wide_color_blend: WideColorBlend,
    pub(crate) vsync: bool,
    /// `desired_maximum_frame_latency` (`window::frame_latency`).
    pub(crate) frame_latency: u32,
    pub(crate) prewarm_effects: crate::PrewarmEffects,
    pub(crate) prewarm_shaders: &'a [crate::ShaderSpec],
}

/// Configures `surface` on `gpu` at `size`. `adjust` sets what the host decides from the
/// translucent alpha mode the surface offers (or refuses it); its answer comes back with the
/// configuration. Errors name the surface as `unsupported` (no presentable format) and
/// `refused()` (a configuration the driver or a gone device refused).
pub(crate) fn configure_surface<T>(
    gpu: &Gpu,
    surface: &wgpu::Surface<'_>,
    size: (u32, u32),
    params: &SurfaceParams<'_>,
    unsupported: &str,
    adjust: impl FnOnce(&mut wgpu::SurfaceConfiguration, Option<wgpu::CompositeAlphaMode>) -> Result<T, SurfaceSetupError>,
    refused: impl FnOnce() -> String,
) -> Result<(wgpu::SurfaceConfiguration, T), SurfaceSetupError> {
    let (mut config, translucent) = surface_config_with_blend(
        surface, &gpu.adapter, size, params.srgb_blend, params.frame_callback_paced,
        params.wide_color, params.wide_color_blend, params.vsync,
    )
    .ok_or_else(|| SurfaceSetupError::unsupported(unsupported))?;
    config.desired_maximum_frame_latency = params.frame_latency;
    let answer = adjust(&mut config, translucent)?;
    // A refused configuration (the driver's, or a device that is gone) leaves a surface wgpu
    // panics on its next drawable; on a live device with an automatic pick, the fallback chain
    // moves on to the next adapter.
    configure_checked(surface, gpu, &config).map_err(|error| SurfaceSetupError::from_configure(&refused(), error))?;
    Ok((config, answer))
}

/// The renderer that draws into a surface configured as `config`: `existing` (a prewarmed one,
/// or the host's own on the same device) moved to its format, or a new one. `marks` records the
/// launch marks a window's first surface reports.
pub(crate) fn build_renderer(
    gpu: &Gpu,
    config: &wgpu::SurfaceConfiguration,
    existing: Option<Renderer>,
    params: &SurfaceParams<'_>,
    marks: bool,
) -> Result<Renderer, SurfaceSetupError> {
    if marks { crate::marks::mark("gpu.surface"); }
    let effective_srgb_blend = effective_srgb_blend_for_config(config, params.srgb_blend);
    let target_format = blend_target(config.format, effective_srgb_blend);
    if marks { crate::marks::mark("renderer.begin"); }
    let mut renderer = match existing {
        Some(mut renderer) => {
            renderer.try_set_format(&gpu.device, target_format).map_err(SurfaceSetupError::from_shader)?;
            renderer
        }
        None => Renderer::try_new_classified(&gpu.device, target_format).map_err(SurfaceSetupError::from_shader)?,
    };
    if marks {
        crate::marks::note("uber", renderer.uber_shader());
        crate::marks::mark("renderer.ready");
    }
    renderer.attach_gpu(gpu);
    renderer.set_srgb_blend(effective_srgb_blend);
    renderer.set_prewarm_effects(params.prewarm_effects);
    renderer.set_prewarm_shaders(params.prewarm_shaders.iter().cloned());
    Ok(renderer)
}

/// The pass that turns premultiplied pixels into straight alpha for a `PostMultiplied` surface on
/// a backend that composites premultiplied pixels (all but Metal: Core Animation composites
/// premultiplied pixels even in wgpu's `PostMultiplied` mode).
pub(crate) fn alpha_pass(gpu: &Gpu, transparent: bool, config: &wgpu::SurfaceConfiguration, format: wgpu::TextureFormat)
    -> Option<crate::render::surface_alpha::AlphaSurface> {
    (transparent && config.alpha_mode == wgpu::CompositeAlphaMode::PostMultiplied
        && gpu.adapter.get_info().backend != wgpu::Backend::Metal)
        .then(|| crate::render::surface_alpha::AlphaSurface::new(&gpu.device, format, (config.width, config.height)))
}
