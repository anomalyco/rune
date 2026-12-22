//! Cached fullscreen pipelines that put the retained `"last frame"` on screen: the exact-texel
//! `Blit` for drawables without `COPY_DST`, and the non-blending transparent `Clear`.
use super::super::BLIT_WGSL;
use crate::pipelines;

/// Fullscreen transparent-clear shader (`blend: None`, clipped to the active scissor rect) so
/// transparent surfaces (`clear == [0.0; 4]`, e.g. overlays) can clear damaged rects in the
/// retained frame without blending over the previous frame's pixels.
#[cfg(not(target_arch = "wasm32"))]
const CLEAR_WGSL: &str = r#"
@vertex fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let points = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(points[index], 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}
"#;
// Keep below the verbatim `r#"` arm so `split_once` extractors read the raw shader.
/// Fullscreen transparent-clear shader on `wasm32`
/// (minified via `crate::wgsl_minify::minify` to preserve the exact WGSL token stream).
#[cfg(target_arch = "wasm32")]
const CLEAR_WGSL: &str = "@vertex fn vs(@builtin(vertex_index)index:u32)->@builtin(position)vec4<f32>{let points=array(vec2(-1.0,-1.0),vec2(3.0,-1.0),vec2(-1.0,3.0));return vec4(points[index],0.0,1.0);}@fragment fn fs()->@location(0)vec4<f32>{return vec4<f32>(0.0,0.0,0.0,0.0);}";

/// Cached fullscreen blit pipeline for targets without `COPY_DST` or preferring render-pass blit.
pub struct Blit {
    pub layout: rune_gpu::BindGroupLayout,
    pub pipeline: rune_gpu::RenderPipeline,
    pub format: rune_gpu::TextureFormat,
}

impl Blit {
    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        let cache = pipelines::cache::for_device(device);
        let mut base_missing = false;
        let mut base = cache.as_ref().and_then(|c| c.get_damage_blit_base()).unwrap_or_else(|| {
            base_missing = true;
            let layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                label: Some("damage blit source"),
                entries: &[rune_gpu::BindGroupLayoutEntry {
                    binding: 0, visibility: rune_gpu::ShaderStages::FRAGMENT, count: None,
                    ty: rune_gpu::BindingType::Texture {
                        sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                        view_dimension: rune_gpu::TextureViewDimension::D2, multisampled: false,
                    },
                }],
            });
            let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                label: Some("damage blit"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
            });
            pipelines::cache::DamageBlitBase { layout, pipeline_layout, module: None }
        });
        let pipeline = cache.as_ref().and_then(|c| c.get_damage_blit(format)).unwrap_or_else(|| {
            let m = base.module.get_or_insert_with(|| {
                base_missing = false;
                let m = crate::dxbc::shader_from_wgsl(device, Some("damage blit"), BLIT_WGSL);
                if let Some(c) = &cache { c.put_damage_blit_base(pipelines::cache::DamageBlitBase { layout: base.layout.clone(), pipeline_layout: base.pipeline_layout.clone(), module: Some(m.clone()) }); }
                m
            });
            let p = pipelines::fullscreen::fullscreen_pipeline(device, pipelines::fullscreen::FullscreenPipeline::tracked("damage blit", &base.pipeline_layout, m, format));
            if let Some(c) = &cache { c.put_damage_blit(format, p.clone()); }
            p
        });
        // Move `base` into the cache and clone only the layout kept here, not every handle in it.
        let layout = if base_missing && let Some(c) = &cache {
            let layout = base.layout.clone();
            c.put_damage_blit_base(base);
            layout
        } else {
            base.layout
        };
        Self { layout, pipeline, format }
    }

    pub fn bind(&self, device: &rune_gpu::Device, view: &rune_gpu::TextureView) -> rune_gpu::BindGroup {
        device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("damage blit source"),
            layout: &self.layout,
            entries: &[rune_gpu::BindGroupEntry {
                binding: 0,
                resource: rune_gpu::BindingResource::TextureView(view),
            }],
        })
    }
}

/// Cached fullscreen exact-texel offset-blit pipeline for render-pass GPU `ScrollBlit`.
///
/// Reuses the precompiled [`crate::pass::blit::BACKDROP_BLIT_WGSL`] shader module, layouts, and
/// per-format pipelines in `DevicePipelineCache` (`backdrop_blit_base` / `backdrop_blit`),
/// packing signed `(src_x - dst_x, src_y - dst_y)` texel offsets into `@builtin(instance_index)`
/// with zero uniform uploads and zero `wgpu::Device` handles retained in `DamageState`.
pub struct OffsetBlit {
    pub layout: rune_gpu::BindGroupLayout,
    pub pipeline: rune_gpu::RenderPipeline,
    pub format: rune_gpu::TextureFormat,
}

impl OffsetBlit {
    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        let cache = pipelines::cache::for_device(device);
        let mut base_missing = false;
        let mut base = cache.as_ref().and_then(|c| c.get_backdrop_blit_base()).unwrap_or_else(|| {
            base_missing = true;
            let layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                label: Some("backdrop blit source"),
                entries: &[rune_gpu::BindGroupLayoutEntry {
                    binding: 0, visibility: rune_gpu::ShaderStages::FRAGMENT, count: None,
                    ty: rune_gpu::BindingType::Texture {
                        sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                        view_dimension: rune_gpu::TextureViewDimension::D2, multisampled: false,
                    },
                }],
            });
            let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                label: Some("backdrop blit"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
            });
            pipelines::cache::BackdropBlitBase { layout, pipeline_layout, module: None }
        });
        let pipeline = cache.as_ref().and_then(|c| c.get_backdrop_blit(format)).unwrap_or_else(|| {
            let m = base.module.get_or_insert_with(|| {
                base_missing = false;
                let m = crate::dxbc::shader_from_wgsl(
                    device,
                    Some("backdrop blit"),
                    crate::pass::blit::BACKDROP_BLIT_WGSL,
                );
                if let Some(c) = &cache {
                    c.put_backdrop_blit_base(pipelines::cache::BackdropBlitBase {
                        layout: base.layout.clone(),
                        pipeline_layout: base.pipeline_layout.clone(),
                        module: Some(m.clone()),
                    });
                }
                m
            });
            let p = pipelines::fullscreen::fullscreen_pipeline(
                device,
                pipelines::fullscreen::FullscreenPipeline::tracked(
                    "backdrop blit",
                    &base.pipeline_layout,
                    m,
                    format,
                ),
            );
            if let Some(c) = &cache { c.put_backdrop_blit(format, p.clone()); }
            p
        });
        let layout = if base_missing && let Some(c) = &cache {
            let layout = base.layout.clone();
            c.put_backdrop_blit_base(base);
            layout
        } else {
            base.layout
        };
        Self { layout, pipeline, format }
    }

    pub fn bind(&self, device: &rune_gpu::Device, view: &rune_gpu::TextureView) -> rune_gpu::BindGroup {
        device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("damage scroll blit source"),
            layout: &self.layout,
            entries: &[rune_gpu::BindGroupEntry {
                binding: 0,
                resource: rune_gpu::BindingResource::TextureView(view),
            }],
        })
    }
}

/// Cached fullscreen transparent-clear pipeline (`blend: None`, scissor-clipped) for
/// translucent targets (`clear == [0.0; 4]`).
pub struct Clear {
    pub pipeline: rune_gpu::RenderPipeline,
    pub format: rune_gpu::TextureFormat,
}

impl Clear {
    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        let cache = pipelines::cache::for_device(device);
        let pipeline = cache.as_ref().and_then(|c| c.get_damage_clear(format)).unwrap_or_else(|| {
            let mut base = cache.as_ref().and_then(|c| c.get_damage_clear_base()).unwrap_or_else(|| {
                let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor { label: Some("damage clear transparent"), bind_group_layouts: &[], immediate_size: 0 });
                pipelines::cache::DamageClearBase { pipeline_layout, module: None }
            });
            let m = base.module.get_or_insert_with(|| {
                let m = crate::dxbc::shader_from_wgsl(device, Some("damage clear transparent"), CLEAR_WGSL);
                if let Some(c) = &cache { c.put_damage_clear_base(pipelines::cache::DamageClearBase { pipeline_layout: base.pipeline_layout.clone(), module: Some(m.clone()) }); }
                m
            });
            let p = pipelines::fullscreen::fullscreen_pipeline(device, pipelines::fullscreen::FullscreenPipeline::tracked("damage clear transparent", &base.pipeline_layout, m, format));
            if let Some(c) = &cache { c.put_damage_clear(format, p.clone()); }
            p
        });
        Self { pipeline, format }
    }
}
