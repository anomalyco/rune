//! Safe lazy inline-WGSL post-copy passes for Linux dmabuf normalization:
//! - Opaque `XRGB`/`XBGR` formats: force alpha channel to `1.0` in place (`ColorWrites::ALPHA`).
//! - `ARGB2101010`/`XRGB2101010`: lossless 10-bit R<->B swap into `Rgb10a2Unorm`.

use crate::native_surface::dmabuf_format::{ALPHA_FILL_WGSL, SWAP_RB_WGSL};
use crate::native_surface::pipeline;

struct SwizzlePipelines {
    layout: wgpu::BindGroupLayout,
    alpha: wgpu::RenderPipeline,
    opaque: wgpu::RenderPipeline,
}

#[derive(Default)]
pub(super) struct PostProcess {
    alpha_pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    swizzle: Option<SwizzlePipelines>,
    scratch: Option<([u32; 2], wgpu::Texture)>,
}

impl PostProcess {
    /// Forces the alpha channel of `target` to `1.0` while leaving copied RGB texels untouched.
    pub(super) fn fill_alpha_one(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
        format: wgpu::TextureFormat,
    ) {
        let idx = self.ensure_alpha_pipeline(device, format);
        let dst_view = target.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("dmabuf alpha fill"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.alpha_pipelines[idx].1);
        pass.draw(0..3, 0..1);
    }

    /// Copies raw 32-bit `A2R10G10B10` texels from `source` into a reusable `Rgb10a2Unorm` scratch
    /// texture, then swaps R and B into `target` (forcing alpha to `1.0` when `opaque` is true).
    pub(super) fn copy_swap_rb_10bit(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::Texture,
        target: &wgpu::Texture,
        size: [u32; 2],
        opaque: bool,
    ) {
        self.ensure_swizzle_pipelines(device);
        let scratch = self.acquire_scratch(device, size);
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
        encoder.copy_texture_to_texture(source.as_image_copy(), scratch.as_image_copy(), extent);
        let Some(swizzle) = self.swizzle.as_ref() else {
            return;
        };
        let src_view = scratch.create_view(&Default::default());
        let dst_view = target.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("dmabuf swap rb"),
            layout: &swizzle.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&src_view),
            }],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("dmabuf swap rb"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(if opaque { &swizzle.opaque } else { &swizzle.alpha });
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
    }

    fn ensure_alpha_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> usize {
        if let Some(i) = self.alpha_pipelines.iter().position(|(f, _)| *f == format) {
            return i;
        }
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("dmabuf alpha fill"),
            source: wgpu::ShaderSource::Wgsl(ALPHA_FILL_WGSL.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("dmabuf alpha fill"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("dmabuf alpha fill"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_fill"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_alpha_one"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALPHA,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.alpha_pipelines.push((format, pipeline));
        self.alpha_pipelines.len() - 1
    }

    fn ensure_swizzle_pipelines(&mut self, device: &wgpu::Device) {
        if self.swizzle.is_some() {
            return;
        }
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("dmabuf swap rb"),
            source: wgpu::ShaderSource::Wgsl(SWAP_RB_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("dmabuf swap rb"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("dmabuf swap rb"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let make = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("dmabuf swap rb"),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_swizzle"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgb10a2Unorm,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        self.swizzle = Some(SwizzlePipelines {
            layout,
            alpha: make("fs_swap_rb"),
            opaque: make("fs_swap_rb_opaque"),
        });
    }

    fn acquire_scratch(&mut self, device: &wgpu::Device, size: [u32; 2]) -> wgpu::Texture {
        if let Some((cached, tex)) = &self.scratch
            && *cached == size
        {
            return tex.clone();
        }
        let mut desc = pipeline::descriptor(size[0], size[1], wgpu::TextureFormat::Rgb10a2Unorm);
        desc.usage |= wgpu::TextureUsages::COPY_DST;
        let tex = device.create_texture(&desc);
        self.scratch = Some((size, tex.clone()));
        tex
    }
}