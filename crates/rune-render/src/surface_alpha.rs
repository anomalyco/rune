//! Convert Rune's premultiplied composition to the straight alpha required by
//! wgpu's straight-alpha surfaces and PNG exports. Metal's CAMetalLayer stays premultiplied.
/// The pass's shader (`surface_alpha.wgsl`).
pub const WGSL: &str = super::uber_wgsl::SURFACE_ALPHA;

pub use rune_paint::subtree_capture::{premul_to_straight_rgba, straight_alpha};

pub struct AlphaSurface {
    pub view: rune_gpu::TextureView,
    // Keeps the backing texture alive for view/bind; resize() reads its extent on non-wasm32.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    texture: rune_staging::OwnedTexture,
    pipeline: rune_gpu::RenderPipeline,
    #[cfg(not(target_arch = "wasm32"))]
    layout: rune_gpu::BindGroupLayout,
    bind: rune_gpu::BindGroup,
    #[cfg(not(target_arch = "wasm32"))]
    format: rune_gpu::TextureFormat,
}

impl AlphaSurface {
    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat, size: (u32, u32)) -> Self {
        let cache = super::pipelines::cache::for_device(device);
        let precompiled_flag = super::pipelines::cache::pass_precompiled();
        let base = cache
            .as_ref()
            .and_then(|c| c.get_surface_alpha_base(precompiled_flag))
            .unwrap_or_else(|| {
                let layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                    label: Some("alpha source"), entries: &[rune_gpu::BindGroupLayoutEntry {
                        binding: 0, visibility: rune_gpu::ShaderStages::FRAGMENT,
                        ty: rune_gpu::BindingType::Texture { sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                            view_dimension: rune_gpu::TextureViewDimension::D2, multisampled: false }, count: None,
                    }],
                });
                let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                    label: Some("alpha conversion"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
                });
                let base = super::pipelines::cache::SurfaceAlphaBase { layout, pipeline_layout, shaders: None };
                if let Some(c) = &cache {
                    c.put_surface_alpha_base(precompiled_flag, base.clone());
                }
                base
            });
        let layout = base.layout.clone();
        let pipeline = cache
            .as_ref()
            .and_then(|c| c.get_surface_alpha(format, precompiled_flag))
            .unwrap_or_else(|| {
                let make = |shaders: &super::dxbc::Shaders| {
                    super::pipelines::fullscreen::fullscreen_pipeline(
                        device,
                        super::pipelines::fullscreen::FullscreenPipeline::shaders(
                            "straight alpha", &base.pipeline_layout, shaders, format,
                        ),
                    )
                };
                let (shaders, pipeline) = if let Some(shaders) = &base.shaders {
                    (shaders.clone(), make(shaders))
                } else {
                    // DX12 takes the bytecode regen_dxbc compiled from this WGSL; elsewhere, or when
                    // it's stale or refused, the WGSL compiles here.
                    let compile = || {
                        let shaders = super::dxbc::Shaders::from_wgsl(device, Some("straight alpha"), WGSL);
                        let pipeline = make(&shaders);
                        (shaders, pipeline)
                    };
                    #[cfg(target_os = "windows")]
                    {
                        super::dxbc::surface_alpha(device, WGSL, &make).unwrap_or_else(compile)
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        compile()
                    }
                };
                if let Some(c) = &cache {
                    if base.shaders.is_none() {
                        c.put_surface_alpha_base(precompiled_flag, super::pipelines::cache::SurfaceAlphaBase {
                            layout: base.layout.clone(),
                            pipeline_layout: base.pipeline_layout.clone(),
                            shaders: Some(shaders),
                        });
                    }
                    c.put_surface_alpha(format, precompiled_flag, pipeline.clone());
                }
                pipeline
            });
        let (texture, view, bind) = Self::target(device, &layout, format, size);
        Self {
            texture,
            view,
            bind,
            pipeline,
            #[cfg(not(target_arch = "wasm32"))]
            layout,
            #[cfg(not(target_arch = "wasm32"))]
            format,
        }
    }
    fn target(device: &rune_gpu::Device, layout: &rune_gpu::BindGroupLayout, format: rune_gpu::TextureFormat, size: (u32, u32))
        -> (rune_staging::OwnedTexture, rune_gpu::TextureView, rune_gpu::BindGroup) {
        let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("premultiplied composition"),
            size: rune_gpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2,
            format, usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_SRC, view_formats: &[],
        }));
        let view = texture.create_view(&Default::default());
        let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("alpha source"), layout,
            entries: &[rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(&view) }],
        });
        (texture, view, bind)
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn resize(&mut self, device: &rune_gpu::Device, size: (u32, u32)) {
        if (self.texture.width(), self.texture.height()) == (size.0.max(1), size.1.max(1)) { return; }
        (self.texture, self.view, self.bind) = Self::target(device, &self.layout, self.format, size);
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn texture(&self) -> &rune_gpu::Texture { &self.texture }
    pub fn draw(&self, encoder: &mut rune_gpu::CommandEncoder, target: &rune_gpu::TextureView) {
        self.draw_timed(encoder, target, None);
    }

    pub fn draw_timed(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        target: &rune_gpu::TextureView,
        timestamp_writes: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
    ) {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("straight alpha"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: target, depth_slice: None, resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })], depth_stencil_attachment: None, timestamp_writes, occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..3, 0..1);
    }
}
