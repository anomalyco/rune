//! Pipeline creation, dynamic uniform uploads, and composition for motion-blurred layers.

use super::{LayerMotionBlurDraw, MotionBlurPipelines, MotionBlurUniforms, source};
use crate::layers::{Planned, Target};
use crate::pass::ActivePass;
use crate::{Renderer, blend_mode_state, metallib, pipelines::cache};
use rune_core::BlendMode;
use std::mem::size_of;
use std::num::NonZeroU64;

fn make_uniform_slab(
    device: &wgpu::Device,
    mb_layout: &wgpu::BindGroupLayout,
    stride: u32,
    capacity: usize,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let bytes = u64::from(stride) * (capacity.max(1) as u64);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("motion blur uniforms"),
        size: bytes,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("motion blur uniforms"),
        layout: mb_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(size_of::<MotionBlurUniforms>() as u64),
            }),
        }],
    });
    (buffer, bind_group)
}

impl MotionBlurPipelines {
    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.size()
    }

    pub fn new(device: &wgpu::Device, bind_layout: &wgpu::BindGroupLayout) -> Self {
        let mb_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("motion blur bind layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(size_of::<MotionBlurUniforms>() as u64),
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("motion blur layer composite"),
            bind_group_layouts: &[Some(bind_layout), Some(&mb_layout)],
            immediate_size: 0,
        });
        let align = device.limits().min_uniform_buffer_offset_alignment.max(1);
        let stride = (size_of::<MotionBlurUniforms>() as u32).next_multiple_of(align);
        let capacity = 8;
        let (uniforms, bind_group) = make_uniform_slab(device, &mb_layout, stride, capacity);
        Self { layout, mb_layout, shader: None, entries: Vec::new(), stride, capacity, uniforms, bind_group }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn drop_shader_module(&mut self) {
        self.shader = None;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_shader_module(&self) -> bool {
        self.shader.is_some()
    }

    pub fn ensure(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, blend: BlendMode) {
        if self.entries.iter().any(|(f, b, _)| *f == format && *b == blend) {
            return;
        }
        let shader = self.shader.get_or_insert_with(|| {
            let wgsl = source();
            crate::dxbc::TrackedShader::from_wgsl(device, Some("motion blur layer composite"), &wgsl)
        });
        let pipeline_cache = cache::borrow_pipeline_cache(device);
        let pipeline = shader.with_module(|shader| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("motion blur layer composite"),
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[Some(metallib::uber_vertex_layout())],
                },
                primitive: metallib::uber_primitive(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend_mode_state(blend)),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: pipeline_cache.as_deref(),
            })
        });
        cache::note_pipeline_compiled(device);
        self.entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        // At most `BlendMode::COUNT` distinct modes: dedup on the stack in first-seen order.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 1;
        for &(_, m, _) in &self.entries {
            if !modes[..len].contains(&m) {
                modes[len] = m;
                len += 1;
            }
        }
        for &mode in &modes[..len] {
            self.ensure(device, format, mode);
        }
    }

    fn upload(
        &mut self,
        device: &wgpu::Device,
        staging: &rune_staging::Staging,
        blurs: &[LayerMotionBlurDraw],
    ) {
        if blurs.is_empty() {
            return;
        }
        if blurs.len() > self.capacity {
            let new_cap = blurs.len().next_power_of_two();
            let (uniforms, bind_group) = make_uniform_slab(device, &self.mb_layout, self.stride, new_cap);
            self.uniforms = uniforms;
            self.bind_group = bind_group;
            self.capacity = new_cap;
        }
        for (idx, draw) in blurs.iter().enumerate() {
            let u = draw.to_uniforms();
            let offset = u64::from(self.stride) * (idx as u64);
            staging.write_buffer(&self.uniforms, offset, bytemuck::bytes_of(&u));
        }
    }

    #[inline]
    pub fn get(&self, format: wgpu::TextureFormat, blend: BlendMode) -> Option<&wgpu::RenderPipeline> {
        self.entries.iter().find(|(f, b, _)| *f == format && *b == blend).map(|(_, _, p)| p)
    }

    #[inline]
    pub fn dynamic_offset(&self, mb_idx: usize) -> u32 {
        (mb_idx as u32) * self.stride
    }
}

impl Renderer {
    /// Ensures the lazy motion-blur composite pipeline exists for every active target format when
    /// the current frame contains at least one visible motion-blurred layer.
    pub fn ensure_motion_blur_layer_pipelines(&mut self, device: &wgpu::Device, plus_lighter: bool) {
        // Runs every frame with an isolated layer: dedup the (at most `BlendMode::COUNT`) modes
        // on the stack in first-seen order instead of allocating a `Vec`.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 0;
        let mut has_mb = false;
        for l in &self.layers.plan {
            if l.planned != Planned::Hidden && l.motion_blur.is_some() {
                has_mb = true;
                if !modes[..len].contains(&l.blend_mode) {
                    modes[len] = l.blend_mode;
                    len += 1;
                }
            }
        }
        if !has_mb {
            return;
        }
        if !modes[..len].contains(&BlendMode::Normal) {
            modes[len] = BlendMode::Normal;
            len += 1;
        }
        if plus_lighter && !modes[..len].contains(&BlendMode::PlusLighter) {
            modes[len] = BlendMode::PlusLighter;
            len += 1;
        }
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        let cache = self
            .layers
            .motion_blur
            .get_or_insert_with(|| MotionBlurPipelines::new(device, &self.bind_layout));
        for &mode in &modes[..len] {
            cache.ensure(device, main_fmt, mode);
            cache.ensure(device, layer_fmt, mode);
            for fmt in self.layers.explicit_formats.iter().copied().chain(self.extra.iter().map(|&(f, _)| f)) {
                cache.ensure(device, fmt, mode);
            }
        }
    }

    /// Uploads uniform blocks for this frame's pending motion-blur draws when the cache is active.
    pub fn upload_layer_motion_blurs(&mut self, device: &wgpu::Device, staging: &rune_staging::Staging) {
        if let Some(cache) = self.layers.motion_blur.as_mut()
            && self.layers.plan.iter().any(|l| l.motion_blur.is_some())
        {
            cache.upload(device, staging, &self.layers.pending_motion_blurs);
        }
    }

    /// Composites a motion-blurred isolated layer into `pass` using `MotionBlurPipelines`.
    pub fn draw_motion_blur_layer(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: wgpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        mb_idx: usize,
    ) {
        let Some(cache) = self.layers.motion_blur.as_ref() else {
            debug_assert!(false, "prepared motion blur layer composite cache");
            return;
        };
        let Some(pipeline) = cache.get(format, blend) else {
            debug_assert!(false, "prepared motion blur layer composite pipeline");
            return;
        };
        let Some(quad) = self.layers.slabs.quad_slice(target.slab_slot.index()) else {
            return;
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &target.composite, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(mb_idx)]);
        pass.set_vertex_buffer(0, quad);
        pass.draw(0..4, 0..1);
    }
}
