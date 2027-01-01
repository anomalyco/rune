//! Lazy fixed-function non-`Normal` [`BlendMode`] layer-composite pipelines.

use super::super::plan::Planned;
use super::super::*;

/// Draws a [`Disposition::InlineErase`] group's plain shapes directly into its parent's offscreen
/// target using the fixed-function `BlendMode::DstOut` uber pipeline.
pub(super) fn draw_inline_erase(
    renderer: &crate::Renderer,
    fx: &Layers,
    pass: &mut ActivePass<'_, '_>,
    format: rune_gpu::TextureFormat,
    target: Option<usize>,
    l: &Layer,
) {
    let Some(t) = target.and_then(|idx| fx.targets.get(idx)).and_then(Option::as_ref) else {
        return;
    };
    let Some((_, _, pipeline)) = fx
        .blend_pipelines
        .iter()
        .find(|(f, m, _)| *f == format && *m == BlendMode::DstOut)
    else {
        debug_assert!(false, "prepared DstOut blend pipeline for inline erase");
        return;
    };
    let (origin, size) = renderer.target_frame(target);
    let outer = pass.scissor();
    let clipped = l.clip != NO_CLIP;
    if clipped {
        let Some(scissor) = super::inline_clip_scissor(l.clip, origin, size, outer, pass.bound())
        else {
            return;
        };
        pass.set_scissor(Some(scissor), size);
    }
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, &t.base, &[]);
    pass.set_vertex_buffer(0, renderer.instances.slice(..));
    renderer.frame_draw_counters.add_draws(1);
    pass.draw(0..4, l.begin + 1..l.end);
    if clipped {
        pass.set_scissor(outer, size);
    }
}

/// Ensures lazy fixed-function composite pipelines exist for every non-`Normal` [`BlendMode`]
/// used by visible standard layers this frame, across all active target formats.
pub(super) fn ensure_blend_mode_pipelines(renderer: &mut crate::Renderer, device: &rune_gpu::Device) {
    const _: () = assert!(BlendMode::COUNT <= 32);
    let mut mode_bits = 0u32;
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
        mode_bits |= 1u32 << l.blend_mode.as_u8();
    }
    if mode_bits == 0 {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::effect_warm::hooks::EffectWarmHooks2FxExt as _;
        let prewarm_mask = (1u32 << BlendMode::DstIn.as_u8())
            | (1u32 << BlendMode::DstOut.as_u8())
            | (1u32 << BlendMode::SrcIn.as_u8());
        let (f0, f1) = (renderer.format, renderer.layer_format());
        let need_harvest = (mode_bits & prewarm_mask) != 0
            && renderer.layers.fx.layers_ref().is_none_or(|fx| {
                [BlendMode::DstIn, BlendMode::DstOut, BlendMode::SrcIn].iter().any(|&m| {
                    (mode_bits & (1u32 << m.as_u8())) != 0
                        && [f0, f1].iter().any(|&f| !fx.blend_pipelines.iter().any(|&(pf, pm, _)| pf == f && pm == m))
                })
            });
        if need_harvest && let Some(warmed) = renderer.harvest_warmed_blend_modes() {
            let fx = renderer.layers.fx.layers_or_init();
            for (fmt, mode, pipe) in warmed {
                if !fx.blend_pipelines.iter().any(|&(f, m, _)| f == fmt && m == mode) {
                    fx.blend_pipelines.push((fmt, mode, pipe));
                }
            }
        }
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
        if (mode_bits & (1u32 << mode.as_u8())) == 0 {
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
    let mut mode_bits = 0u32;
    let Some(fx) = renderer.layers.fx.layers_ref() else { return };
    for &(_, mode, _) in &fx.blend_pipelines {
        mode_bits |= 1u32 << mode.as_u8();
    }
    if mode_bits == 0 {
        return;
    }
    for mode in BlendMode::ALL {
        if (mode_bits & (1u32 << mode.as_u8())) != 0 {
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
