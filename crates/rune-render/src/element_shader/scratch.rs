//! Offscreen input texture, uniform buffer, and fragment pass for one active element shader.
use std::mem::size_of;

use super::abi::UniformBlock;
use super::{Cache, CompileState, ElementShaderDraw};

impl Cache {
    /// Allocates an offscreen input texture and uniform buffer matching `size` (the owning layer
    /// target's bucket size).
    pub fn scratch(&self, device: &wgpu::Device, size: wgpu::Extent3d) -> Scratch {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("element shader input"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("element shader uniforms"),
            size: size_of::<UniformBlock>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("element shader bind group"),
            layout: &self.bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniforms.as_entire_binding(),
                },
            ],
        });
        Scratch {
            texture,
            view,
            uniforms,
            bind_group,
            pipeline_hash: None,
            size: [0.0; 2],
            last_key: None,
        }
    }

    /// Runs the compiled fragment shader reading `scratch.texture` (`t_src`) and writing into
    /// `destination` (the layer's composite target).
    pub fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scratch: &Scratch,
        destination: &wgpu::TextureView,
    ) {
        let Some(hash) = scratch.pipeline_hash else { return };
        let Some(CompileState::Working(pipeline)) =
            self.entries.iter().find(|e| e.hash == hash).map(|e| &e.state)
        else {
            return;
        };
        if scratch.size[0] <= 0.0 || scratch.size[1] <= 0.0 {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("element shader"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: destination,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_viewport(0.0, 0.0, scratch.size[0], scratch.size[1], 0.0, 1.0);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &scratch.bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Per-target input texture and uniform buffer for an active element shader pass.
pub struct Scratch {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub uniforms: wgpu::Buffer,
    pub bind_group: wgpu::BindGroup,
    pub pipeline_hash: Option<u64>,
    pub size: [f32; 2],
    pub last_key: Option<(u64, [u32; 4], bool)>,
}

impl Scratch {
    #[inline]
    pub fn active(&self) -> bool {
        self.pipeline_hash.is_some()
    }

    #[inline]
    pub fn bytes(&self) -> u64 {
        u64::from(self.texture.width())
            * u64::from(self.texture.height())
            * u64::from(self.texture.format().block_copy_size(None).unwrap())
    }

    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.size()
    }

    pub fn forget_uniforms(&mut self) {
        self.last_key = None;
    }

    pub fn prepare(
        &mut self,
        staging: &rune_staging::Staging,
        draw: &ElementShaderDraw,
        pipeline_hash: u64,
        layer_rect: [f32; 4],
        srgb_blend: bool,
    ) {
        self.pipeline_hash = Some(pipeline_hash);
        self.size = [layer_rect[2], layer_rect[3]];
        let key = (draw.state_hash, layer_rect.map(f32::to_bits), srgb_blend);
        if self.last_key == Some(key) {
            return;
        }
        let block = draw.uniform_block(layer_rect, srgb_blend);
        staging.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&block));
        self.last_key = Some(key);
    }
}
