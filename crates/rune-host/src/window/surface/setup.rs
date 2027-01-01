//! Configuring a new GPU surface and building the renderer that draws into it, shared by a
//! window's first surface, its replacement after a lost device, its same-device recreation, and
//! an overlay's surface.

use crate::render::{Gpu, Renderer, SurfaceSetupError};

use super::{
    WideColorBlend, WideColorDepth, apply_wide_color_depth, blend_target, configure_checked,
    effective_srgb_blend_for_config, surface_config_with_present_mode,
};

/// What a host asks of every surface it configures and the renderer that draws into it.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct SurfaceParams<'a> {
    #[doc(hidden)] pub srgb_blend: bool,
    /// The host gates each present on a compositor frame callback (Wayland).
    #[doc(hidden)] pub frame_callback_paced: bool,
    #[doc(hidden)] pub wide_color: bool,
    #[doc(hidden)] pub wide_color_blend: WideColorBlend,
    #[doc(hidden)] pub wide_color_depth: WideColorDepth,
    #[doc(hidden)] pub vsync: bool,
    /// Explicit swap-chain presentation mode override (`App::present_mode`, `OverlaySpec::present_mode`).
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    /// Per-surface opt-in lifting Apple Silicon's default `8 MiB` retained-damage cap.
    #[doc(hidden)] pub retain_large_damage: bool,
    /// Optional per-surface `El::cache` offscreen GPU layer budget override in bytes.
    #[doc(hidden)] pub layer_cache_budget: Option<u64>,
    /// `desired_maximum_frame_latency` (`window::frame_latency`).
    #[doc(hidden)] pub frame_latency: u32,
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    #[doc(hidden)] pub prewarm_shaders: &'a [crate::ShaderSpec],
}

/// Configures `surface` on `gpu` at `size`. `adjust` sets what the host decides from the
/// translucent alpha mode the surface offers (or refuses it); its answer comes back with the
/// configuration. Errors name the surface as `unsupported` (no presentable format) and
/// `refused()` (a configuration the driver or a gone device refused).
#[doc(hidden)] pub fn configure_surface<T>(
    gpu: &Gpu,
    surface: &rune_gpu::Surface<'_>,
    size: (u32, u32),
    params: &SurfaceParams<'_>,
    unsupported: &str,
    adjust: impl FnOnce(&mut rune_gpu::SurfaceConfiguration, Option<rune_gpu::CompositeAlphaMode>) -> Result<T, SurfaceSetupError>,
    refused: impl FnOnce() -> String,
) -> Result<(rune_gpu::SurfaceConfiguration, T), SurfaceSetupError> {
    let (mut config, translucent) = surface_config_with_present_mode(
        surface, &gpu.adapter, size, params.srgb_blend, params.frame_callback_paced,
        params.wide_color, params.wide_color_blend, params.vsync, params.present_mode,
        params.frame_latency,
    )
    .ok_or_else(|| SurfaceSetupError::unsupported(unsupported))?;
    let answer = adjust(&mut config, translucent)?;
    #[cfg(target_os = "linux")]
    if params.frame_callback_paced {
        let info = gpu.adapter.get_info();
        let compositor = crate::gpu::pick::compositor_pci();
        crate::gpu::pick::probe_wayland_cross_gpu_present(&info, &gpu.device, compositor.as_deref())
            .map_err(SurfaceSetupError::unsupported)?;
    }
    apply_wide_color_depth(surface, params.wide_color_depth);
    // A refused configuration (the driver's, or a device that is gone) leaves a surface wgpu
    // panics on its next drawable; on a live device with an automatic pick, the fallback chain
    // moves on to the next adapter.
    configure_checked(surface, gpu, &config).map_err(|error| SurfaceSetupError::from_configure(&refused(), error))?;
    Ok((config, answer))
}

/// Resolves speculative effect prewarming for a window or overlay host attached to a GPU adapter.
///
/// Software GPU adapters (`wgpu::DeviceType::Cpu`: Windows WARP, Linux Mesa `lavapipe`/`llvmpipe`)
/// skip speculative background effect compilation so they do not spend CPU and RAM compiling
/// shaders that apps avoid on software renderers. Direct `Renderer::set_prewarm_effects` callers
/// are unaffected.
#[doc(hidden)] pub const fn host_prewarm_effects(
    requested: crate::PrewarmEffects,
    device_type: rune_gpu::DeviceType,
) -> crate::PrewarmEffects {
    if matches!(device_type, rune_gpu::DeviceType::Cpu) {
        crate::PrewarmEffects::NONE
    } else {
        requested
    }
}

/// The renderer that draws into a surface configured as `config`: `existing` (a prewarmed one,
/// or the host's own on the same device) moved to its format, or a new one. `marks` records the
/// launch marks a window's first surface reports.
#[doc(hidden)] pub fn build_renderer(
    gpu: &Gpu,
    config: &rune_gpu::SurfaceConfiguration,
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
    if params.retain_large_damage {
        renderer.core.set_retained_damage_policy(
            rune_render_core::damaged::RetainedDamagePolicy::for_adapter(Some(&gpu.adapter))
                .with_large_damage_opt_in(true),
        );
    }
    renderer.set_srgb_blend(effective_srgb_blend);
    if let Some(bytes) = params.layer_cache_budget {
        renderer.set_cache_budget(bytes);
    }
    renderer.core.set_prewarm_effects_if_hooked(host_prewarm_effects(
        params.prewarm_effects,
        gpu.adapter.get_info().device_type,
    ));
    crate::render::runtime_hooks::set_prewarm_shaders(&mut renderer, params.prewarm_shaders);
    Ok(renderer)
}

/// The pass that turns premultiplied pixels into straight alpha for a `PostMultiplied` surface on
/// a backend that composites premultiplied pixels (all but Metal: Core Animation composites
/// premultiplied pixels even in wgpu's `PostMultiplied` mode).
#[doc(hidden)] pub fn alpha_pass(gpu: &Gpu, transparent: bool, config: &rune_gpu::SurfaceConfiguration, format: rune_gpu::TextureFormat)
    -> Option<crate::render::surface_alpha::AlphaSurface> {
    (transparent && config.alpha_mode == rune_gpu::CompositeAlphaMode::PostMultiplied
        && gpu.adapter.get_info().backend != rune_gpu::Backend::Metal)
        .then(|| crate::render::surface_alpha::AlphaSurface::new(&gpu.device, format, (config.width, config.height)))
}

#[cfg(test)]
mod tests {
    use super::host_prewarm_effects;
    use crate::PrewarmEffects;
    use rune_gpu::DeviceType;

    #[test]
    fn host_prewarm_effects_skips_software_cpu_adapter() {
        for requested in [
            PrewarmEffects::NONE,
            PrewarmEffects::ISOLATION,
            PrewarmEffects::PLUS_LIGHTER,
            PrewarmEffects::LAYER_BLUR,
            PrewarmEffects::BACKDROP_BLUR,
            PrewarmEffects::ISOLATION | PrewarmEffects::BACKDROP_BLUR,
            PrewarmEffects::ALL,
        ] {
            assert_eq!(
                host_prewarm_effects(requested, DeviceType::Cpu),
                PrewarmEffects::NONE,
                "software adapter must skip speculative prewarm for {requested:?}"
            );
        }
    }

    #[test]
    fn host_prewarm_effects_preserves_non_cpu_adapters() {
        let non_cpu = [
            DeviceType::IntegratedGpu,
            DeviceType::DiscreteGpu,
            DeviceType::VirtualGpu,
            DeviceType::Other,
        ];
        let cases = [
            PrewarmEffects::NONE,
            PrewarmEffects::ISOLATION,
            PrewarmEffects::PLUS_LIGHTER,
            PrewarmEffects::LAYER_BLUR,
            PrewarmEffects::BACKDROP_BLUR,
            PrewarmEffects::ISOLATION | PrewarmEffects::BACKDROP_BLUR,
            PrewarmEffects::ALL,
        ];
        for device_type in non_cpu {
            for requested in cases {
                assert_eq!(
                    host_prewarm_effects(requested, device_type),
                    requested,
                    "{device_type:?} must preserve requested prewarm {requested:?}"
                );
            }
        }
    }
}
