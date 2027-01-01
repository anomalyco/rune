//! Off-thread effect pipeline builders executed by [`super::worker::run_worker`].

use super::*;

pub(super) fn checked_build<T>(device: &rune_gpu::Device, build: impl FnOnce() -> T) -> Result<T, String> {
    let (value, errors) = rune_gpu::health::with_error_scopes(device, build);
    match errors.internal.or(errors.memory).or(errors.validation) {
        None => Ok(value),
        Some(err) => Err(err.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_isolation(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    shader: &mut Option<dxbc::Shaders>,
    uber_key: crate::pipelines::cache::UberKey,
    is_software_adapter: bool,
    format: rune_gpu::TextureFormat,
    layer_format: rune_gpu::TextureFormat,
    vertex_entry: &'static str,
    #[cfg(any(test, feature = "test-hooks"))] refuse: Option<breaker::Feature>,
) -> Result<WarmedIsolation, String> {
    use crate::pipelines::cache;
    #[cfg(any(test, feature = "test-hooks"))]
    let refused = refuse == Some(breaker::Feature::Isolation);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let refused = false;
    let target_format = if refused { rune_gpu::TextureFormat::Rgba8Snorm } else { layer_format };
    let device_cache = (!refused).then(|| cache::for_device(device)).flatten();
    let target_key = cache::UberPipelineKey { uber: uber_key, format: target_format, vertex_entry, blend: Blend::SourceOver };
    let mut local_shader = shader.clone();
    let mut any_rebuilt = false;
    let (built, cacheable_composites) = checked_build(device, || {
        let mut build = |fmt, entry| {
            let (p, rebuilt) = Renderer::build_uber_pipeline_lazy(device, uber_key, layout, &mut local_shader, fmt, entry, Blend::SourceOver);
            any_rebuilt |= rebuilt;
            p
        };
        let target = device_cache
            .as_ref()
            .and_then(|c| c.get_uber_pipeline(target_key))
            .unwrap_or_else(|| build(target_format, vertex_entry));
        let mut composites = Vec::new();
        let mut cacheable = Vec::new();
        let mut push_composite = |dst_fmt, build_fmt| {
            let pinned = if refused {
                None
            } else {
                crate::pipelines::warp_pinned_layer_composite(
                    device,
                    layout,
                    uber_key,
                    is_software_adapter,
                    build_fmt,
                    "layer composite",
                    crate::blend_state(Blend::SourceOver),
                )
            };
            if let Some(p) = pinned {
                // Already cached in `DevicePipelineCache`'s dedicated WARP family; never insert a
                // pinned-layer PSO into `uber_pipelines`.
                composites.push((dst_fmt, p));
            } else if vertex_entry != "vs" {
                let key = cache::UberPipelineKey { uber: uber_key, format: build_fmt, vertex_entry: "vs", blend: Blend::SourceOver };
                let p = device_cache
                    .as_ref()
                    .and_then(|c| c.get_uber_pipeline(key))
                    .unwrap_or_else(|| build(build_fmt, "vs"));
                composites.push((dst_fmt, p.clone()));
                cacheable.push((dst_fmt, p));
            }
        };
        push_composite(format, format);
        if format != layer_format {
            push_composite(layer_format, target_format);
        }
        (WarmedIsolation { target, composites }, cacheable)
    })?;
    if let Some(s) = local_shader {
        if any_rebuilt && let Some(c) = &device_cache {
            c.set_uber_shader(uber_key, s.clone());
        }
        if shader.is_none() {
            *shader = Some(s);
        }
    }
    if let Some(c) = &device_cache {
        c.put_uber_pipeline(target_key, built.target.clone());
        for (fmt, pipe) in cacheable_composites {
            c.put_uber_pipeline(
                cache::UberPipelineKey { uber: uber_key, format: fmt, vertex_entry: "vs", blend: Blend::SourceOver },
                pipe,
            );
        }
    }
    Ok(built)
}

pub(crate) fn build_affine_impl(device: &rune_gpu::Device, bind_layout: &rune_gpu::BindGroupLayout, uber_key: crate::pipelines::cache::UberKey, format: rune_gpu::TextureFormat, layer_format: rune_gpu::TextureFormat, cancelled: &dyn Fn() -> bool) -> Option<layers::affine::AffinePipelines> {
    let affine = checked_build(device, || {
        let mut a = layers::affine::AffinePipelines::new(device, bind_layout, uber_key);
        a.ensure(device, format, BlendMode::Normal);
        if layer_format != format && !cancelled() { a.ensure(device, layer_format, BlendMode::Normal); }
        a.drop_shader_module();
        a
    }).ok();
    if affine.is_some() { crate::pipelines::cache::flush_pipeline_cache_async(device); }
    affine
}

pub(crate) fn build_mask_impl(device: &rune_gpu::Device, bind_layout: &rune_gpu::BindGroupLayout, uber_key: crate::pipelines::cache::UberKey, format: rune_gpu::TextureFormat, layer_format: rune_gpu::TextureFormat, cancelled: &dyn Fn() -> bool) -> Option<layers::mask::MaskPipelines> {
    let mask = checked_build(device, || {
        let mut m = layers::mask::MaskPipelines::new(device, bind_layout, uber_key);
        m.ensure(device, format, BlendMode::Normal);
        if layer_format != format && !cancelled() { m.ensure(device, layer_format, BlendMode::Normal); }
        m.drop_shader_module();
        m
    }).ok();
    if mask.is_some() { crate::pipelines::cache::flush_pipeline_cache_async(device); }
    mask
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_plus_lighter(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    shader: &mut Option<dxbc::Shaders>,
    uber_key: crate::pipelines::cache::UberKey,
    is_software_adapter: bool,
    layer_format: rune_gpu::TextureFormat,
    vertex_entry: &'static str,
    #[cfg(any(test, feature = "test-hooks"))] refuse: Option<breaker::Feature>,
) -> Result<(rune_gpu::RenderPipeline, rune_gpu::RenderPipeline), String> {
    use crate::pipelines::cache;
    #[cfg(any(test, feature = "test-hooks"))]
    let refused = refuse == Some(breaker::Feature::PlusLighter);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let refused = false;
    let target_format = if refused { rune_gpu::TextureFormat::Rgba8Snorm } else { layer_format };
    let device_cache = (!refused).then(|| cache::for_device(device)).flatten();
    let primary_key = cache::UberPipelineKey { uber: uber_key, format: target_format, vertex_entry, blend: Blend::PlusLighter };
    let comp_key = cache::UberPipelineKey { uber: uber_key, format: target_format, vertex_entry: "vs", blend: Blend::PlusLighter };
    let mut local_shader = shader.clone();
    let mut any_rebuilt = false;
    let (primary, composite, cache_composite) = checked_build(device, || {
        let mut build = |entry| {
            let (p, rebuilt) = Renderer::build_uber_pipeline_lazy(device, uber_key, layout, &mut local_shader, target_format, entry, Blend::PlusLighter);
            any_rebuilt |= rebuilt;
            p
        };
        let primary = device_cache
            .as_ref()
            .and_then(|c| c.get_uber_pipeline(primary_key))
            .unwrap_or_else(|| build(vertex_entry));
        let pinned = if refused {
            None
        } else {
            crate::pipelines::warp_pinned_layer_composite(
                device,
                layout,
                uber_key,
                is_software_adapter,
                target_format,
                "layer composite plus lighter",
                crate::blend_state(Blend::PlusLighter),
            )
        };
        let (composite, cache_composite) = if let Some(p) = pinned {
            (p, false)
        } else if vertex_entry == "vs" {
            (primary.clone(), false)
        } else {
            let p = device_cache
                .as_ref()
                .and_then(|c| c.get_uber_pipeline(comp_key))
                .unwrap_or_else(|| build("vs"));
            (p, true)
        };
        (primary, composite, cache_composite)
    })?;
    if let Some(s) = local_shader {
        if any_rebuilt && let Some(c) = &device_cache {
            c.set_uber_shader(uber_key, s.clone());
        }
        if shader.is_none() {
            *shader = Some(s);
        }
    }
    if let Some(c) = &device_cache {
        c.put_uber_pipeline(primary_key, primary.clone());
        if cache_composite {
            c.put_uber_pipeline(comp_key, composite.clone());
        }
    }
    Ok((primary, composite))
}


/// Porter-Duff composite blend modes warmed by [`PrewarmEffects::BLEND_MODES`] (used by
/// `El::clip_path`, Lottie alpha/inverted-alpha track mattes, mask stacks, and Fill/DropShadow).
pub(crate) const PREWARM_BLEND_MODES: [rune_core::BlendMode; 3] = [
    rune_core::BlendMode::DstIn,
    rune_core::BlendMode::DstOut,
    rune_core::BlendMode::SrcIn,
];

/// Builds fixed-function Porter-Duff composite pipelines from the uber shader for `format` and
/// `layer_format` (deduplicated).
#[allow(clippy::too_many_arguments)]
pub(super) fn build_blend_modes(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    shader: &mut Option<dxbc::Shaders>,
    uber_key: crate::pipelines::cache::UberKey,
    is_software_adapter: bool,
    format: rune_gpu::TextureFormat,
    layer_format: rune_gpu::TextureFormat,
    cancelled: &dyn Fn() -> bool,
) -> Option<super::WarmedBlendModes> {
    let device_cache = crate::pipelines::cache::for_device(device);
    let mut local_shader = shader.clone();
    if local_shader.is_none() {
        local_shader = device_cache
            .as_ref()
            .and_then(|c| c.get_uber(uber_key))
            .and_then(|u| u.shader);
    }
    let formats: &[rune_gpu::TextureFormat] = if format == layer_format {
        &[format]
    } else {
        &[format, layer_format]
    };
    let mut out = Vec::with_capacity(formats.len() * PREWARM_BLEND_MODES.len());
    let mut any_rebuilt = false;
    for &mode in &PREWARM_BLEND_MODES {
        let blend = crate::blend_mode_state(mode);
        for &fmt in formats {
            if cancelled() {
                return None;
            }
            let built = checked_build(device, || {
                if let Some(pinned) = crate::pipelines::warp_pinned_layer_composite(
                    device, layout, uber_key, is_software_adapter, fmt, "layer blend", blend,
                ) {
                    return pinned;
                }
                let make = |s: &dxbc::Shaders| {
                    Renderer::pipeline_with(device, layout, s, fmt, "vs", "layer blend", blend)
                };
                if let Some(s) = local_shader.as_ref() {
                    make(s)
                } else {
                    let (rebuilt, p) = Renderer::compile_uber_for_key(device, uber_key, make);
                    local_shader = Some(rebuilt);
                    any_rebuilt = true;
                    p
                }
            });
            if let Ok(p) = built {
                out.push((fmt, mode, p));
            }
        }
    }
    if let Some(s) = local_shader {
        if any_rebuilt && let Some(c) = &device_cache {
            c.set_uber_shader(uber_key, s.clone());
        }
        if shader.is_none() {
            *shader = Some(s);
        }
    }
    (!out.is_empty()).then_some(out)
}

pub(crate) fn build_layer_blur_impl(
    device: &rune_gpu::Device,
    layer_format: rune_gpu::TextureFormat,
    #[cfg(any(test, feature = "test-hooks"))] refuse: Option<breaker::Feature>,
) -> Result<layer_blur::Pipeline, String> {
    use crate::pipelines::cache;
    #[cfg(any(test, feature = "test-hooks"))]
    let refused = refuse == Some(breaker::Feature::LayerBlur);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let refused = false;
    let target_format = if refused { rune_gpu::TextureFormat::Rgba8Snorm } else { layer_format };
    let precompiled = cache::pass_precompiled();
    let device_cache = (!refused).then(|| cache::for_device(device)).flatten();
    if let Some(cached) = device_cache.as_ref().and_then(|c| c.get_layer_blur(target_format, precompiled)) {
        return Ok(cached);
    }
    let built = checked_build(device, || layer_blur::Pipeline::new_uncached_inner(device, target_format))?;
    if let Some(c) = &device_cache {
        c.put_layer_blur(target_format, precompiled, built.clone());
    }
    Ok(built)
}

pub(crate) fn build_scroll_fade_blur_impl(
    device: &rune_gpu::Device,
    bind_layout: &rune_gpu::BindGroupLayout,
    uber_key: crate::pipelines::cache::UberKey,
    format: rune_gpu::TextureFormat,
    layer_format: rune_gpu::TextureFormat,
    cancelled: &dyn Fn() -> bool,
) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines> {
    let sfb = checked_build(device, || {
        let mut sfb = layers::scroll_fade_blur::ScrollFadeBlurPipelines::new(device, bind_layout, uber_key);
        sfb.ensure_pass1(device, layer_format);
        if cancelled() {
            return None;
        }
        sfb.ensure_pass2(device, format, BlendMode::Normal);
        if layer_format != format && !cancelled() {
            sfb.ensure_pass2(device, layer_format, BlendMode::Normal);
        }
        sfb.drop_shader_modules();
        Some(sfb)
    })
    .ok()
    .flatten();
    if sfb.is_some() {
        crate::pipelines::cache::flush_pipeline_cache_async(device);
    }
    sfb
}

pub(crate) fn build_blur_atlas_impl(
    device: &rune_gpu::Device,
    bind_layout: &rune_gpu::BindGroupLayout,
    uber_key: crate::pipelines::cache::UberKey,
    format: rune_gpu::TextureFormat,
    layer_format: rune_gpu::TextureFormat,
    cancelled: &dyn Fn() -> bool,
) -> Option<layers::blur_atlas::BlurAtlasPipelines> {
    let ba = checked_build(device, || {
        let mut ba = layers::blur_atlas::BlurAtlasPipelines::new_with_key(device, bind_layout, uber_key);
        ba.ensure_blur(device, layer_format);
        if cancelled() { return None; }
        ba.ensure_for_format(device, format);
        if layer_format != format && !cancelled() { ba.ensure_for_format(device, layer_format); }
        ba.drop_shader_modules();
        Some(ba)
    }).ok().flatten();
    if ba.is_some() { crate::pipelines::cache::flush_pipeline_cache_async(device); }
    ba
}
