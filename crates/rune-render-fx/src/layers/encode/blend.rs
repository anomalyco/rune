//! Lazy fixed-function non-`Normal` [`BlendMode`] layer-composite pipelines.

use super::super::plan::Planned;
use super::super::*;

/// Ensures lazy fixed-function composite pipelines exist for every non-`Normal` [`BlendMode`]
/// used by visible standard layers this frame, across all active target formats.
pub(super) fn ensure_blend_mode_pipelines(renderer: &mut crate::Renderer, device: &rune_gpu::Device) {
    const _: () = assert!(BlendMode::COUNT <= 16);
    let mut mode_bits = 0u16;
    let Some(fx) = renderer.layers.fx.layers_ref() else { return };
    for l in &fx.plan {
        if l.planned == Planned::Hidden || l.blend_mode.is_normal() {
            continue;
        }
        if l.mask.is_some()
            || l.motion_blur.is_some()
            || l.uses_filtered_composite()
            || matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_)))
        {
            continue;
        }
        mode_bits |= 1u16 << l.blend_mode.as_u8();
    }
    if mode_bits == 0 {
        return;
    }
    let mut formats: Vec<rune_gpu::TextureFormat> =
        Vec::with_capacity(2 + renderer.layers.explicit_formats.len() + renderer.extra.len());
    for fmt in [renderer.format, renderer.layer_format()]
        .into_iter()
        .chain(renderer.layers.explicit_formats.iter().copied())
        .chain(renderer.extra.iter().map(|&(f, _)| f))
    {
        if !formats.contains(&fmt) {
            formats.push(fmt);
        }
    }
    for mode in BlendMode::ALL {
        if (mode_bits & (1u16 << mode.as_u8())) == 0 {
            continue;
        }
        for &fmt in &formats {
            ensure_blend_mode_pipeline(renderer, device, fmt, mode);
        }
    }
}

/// Ensures any already-compiled [`BlendMode`] composite pipelines also exist for `format`.
pub(super) fn ensure_blend_modes_for_format(
    renderer: &mut crate::Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) {
    let mut mode_bits = 0u16;
    let Some(fx) = renderer.layers.fx.layers_ref() else { return };
    for &(_, mode, _) in &fx.blend_pipelines {
        mode_bits |= 1u16 << mode.as_u8();
    }
    if mode_bits == 0 {
        return;
    }
    for mode in BlendMode::ALL {
        if (mode_bits & (1u16 << mode.as_u8())) != 0 {
            ensure_blend_mode_pipeline(renderer, device, format, mode);
        }
    }
}

fn ensure_blend_mode_pipeline(
    renderer: &mut crate::Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
    mode: BlendMode,
) {
    if renderer
        .layers
        .fx
        .layers_ref()
        .is_some_and(|fx| fx.blend_pipelines.iter().any(|(f, m, _)| *f == format && *m == mode))
    {
        return;
    }
    let blend = crate::blend_mode_state(mode);
    let pipeline = if let Some(pinned) =
        renderer.warp_pinned_layer_composite(device, format, "layer blend", blend)
    {
        pinned
    } else {
        let layout = &renderer.layout;
        let make = |s: &dxbc::Shaders| {
            crate::Renderer::pipeline_with(device, layout, s, format, "vs", "layer blend", blend)
        };
        if let Some(s) = renderer.shader.as_ref() {
            make(s)
        } else {
            let device_cache = (format != rune_gpu::TextureFormat::Rgba8Snorm)
                .then(|| crate::pipelines::cache::for_device(device))
                .flatten();
            if let Some(s) = device_cache
                .as_ref()
                .and_then(|c| c.get_uber(renderer.uber_key))
                .and_then(|u| u.shader)
            {
                let p = make(&s);
                renderer.shader = Some(s);
                p
            } else {
                let (rebuilt, p) =
                    crate::Renderer::compile_uber_for_key(device, renderer.uber_key, make);
                if let Some(c) = &device_cache {
                    c.set_uber_shader(renderer.uber_key, rebuilt.clone());
                }
                renderer.shader = Some(rebuilt);
                p
            }
        }
    };
    renderer.layers.fx.layers_or_init().blend_pipelines.push((format, mode, pipeline));
}
