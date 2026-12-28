//! Lazily compiled, bounded-cache GPU pass for [`RuntimeShader`].

#![forbid(unsafe_code)]

use std::num::NonZeroU64;

use rune_paint::{ShaderSampling, TileMode};

use super::{
    MAX_CACHED_MODULES, MAX_CACHED_PIPELINES, MAX_CHILD_SHADERS, RuntimeShader, RuntimeShaderChild,
    RuntimeShaderError,
};
use crate::layer_blur::{packed_uniform_stride, work_target_size};
use crate::paint_shader::{GpuShaderImage, PaintShaderPass};

struct CachedModule {
    id: u64,
    shaders: crate::dxbc::Shaders,
    last_used: u64,
}

struct CachedPipeline {
    id: u64,
    format: rune_gpu::TextureFormat,
    pipeline: rune_gpu::RenderPipeline,
    last_used: u64,
}

struct LayoutPair {
    bind: rune_gpu::BindGroupLayout,
    pipeline: rune_gpu::PipelineLayout,
}

/// Lazily compiled, bounded-cache GPU evaluator for [`RuntimeShader`].
#[derive(Default)]
pub struct RuntimeShaderPass {
    layouts: [Option<LayoutPair>; MAX_CHILD_SHADERS + 1],
    modules: Vec<CachedModule>,
    pipelines: Vec<CachedPipeline>,
    tick: u64,
    dummy: Option<(rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    scratch: Vec<(rune_gpu::TextureFormat, rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    uniform_buf: Option<rune_staging::OwnedBuffer>,
    uniform_cursor: u64,
    retired_uniforms: Vec<rune_staging::OwnedBuffer>,
    staging: Vec<u8>,
}

impl RuntimeShaderPass {
    /// Creates an empty pass with zero GPU allocations until the first encode.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets the per-frame uniform sub-allocation cursor and drops retired uniform buffers.
    pub fn begin_frame(&mut self) {
        self.uniform_cursor = 0;
        self.retired_uniforms.clear();
    }

    /// Drops cached `ShaderModule`s on idle trim while keeping compiled pipelines warm.
    #[inline]
    pub fn drop_shader_modules(&mut self) {
        self.modules.clear();
    }

    /// Releases pooled scratch textures, uniform buffers, and cached shader modules/pipelines.
    pub fn release(&mut self) {
        self.modules.clear();
        self.pipelines.clear();
        self.scratch.clear();
        self.dummy = None;
        self.uniform_buf = None;
        self.uniform_cursor = 0;
        self.retired_uniforms.clear();
        self.staging.clear();
        self.staging.shrink_to_fit();
    }

    /// Number of currently cached GPU render pipelines.
    #[inline]
    pub fn cached_pipeline_count(&self) -> usize {
        self.pipelines.len()
    }

    /// Number of currently cached shader modules.
    #[inline]
    pub fn cached_module_count(&self) -> usize {
        self.modules.len()
    }

    /// Total logical GPU bytes held by pooled child-shader scratch and dummy textures.
    pub fn scratch_bytes(&self) -> u64 {
        let s: u64 = self
            .scratch
            .iter()
            .map(|(_, t, _)| crate::residency::texture_logical_bytes(t))
            .sum();
        let d = self
            .dummy
            .as_ref()
            .map_or(0, |(t, _)| crate::residency::texture_logical_bytes(t));
        s.saturating_add(d)
    }

    fn ensure_layout(&mut self, device: &rune_gpu::Device, child_count: usize) {
        if self.layouts[child_count].is_some() {
            return;
        }
        let mut entries = Vec::with_capacity(1 + child_count);
        entries.push(rune_gpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Buffer {
                ty: rune_gpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        });
        for i in 0..child_count {
            entries.push(rune_gpu::BindGroupLayoutEntry {
                binding: (1 + i) as u32,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Texture {
                    sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                    view_dimension: rune_gpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
        }
        let bind = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("runtime shader inputs"),
            entries: &entries,
        });
        let pipeline = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("runtime shader"),
            bind_group_layouts: &[Some(&bind)],
            immediate_size: 0,
        });
        self.layouts[child_count] = Some(LayoutPair { bind, pipeline });
    }

    fn ensure_pipeline(
        &mut self,
        device: &rune_gpu::Device,
        shader: &RuntimeShader,
        format: rune_gpu::TextureFormat,
    ) -> Result<usize, RuntimeShaderError> {
        self.tick = self.tick.wrapping_add(1);
        let now = self.tick;
        if let Some(idx) = self
            .pipelines
            .iter()
            .position(|p| p.id == shader.id && p.format == format)
        {
            self.pipelines[idx].last_used = now;
            return Ok(idx);
        }
        let child_count = shader.program.children.len();
        let existing_mod = self
            .modules
            .iter_mut()
            .find(|m| m.id == shader.id)
            .map(|m| {
                m.last_used = now;
                m.shaders.clone()
            });
        if existing_mod.is_none() && !crate::layers::filter::can_compile_runtime_wgsl(device) {
            return Err(RuntimeShaderError::Unavailable);
        }
        self.ensure_layout(device, child_count);
        let Some(layout) = self.layouts[child_count].as_ref() else {
            return Err(RuntimeShaderError::Unavailable);
        };
        let cache = crate::pipelines::cache::borrow_pipeline_cache(device);
        let had_mod = existing_mod.is_some();
        let built = crate::shader_check::checked_sync(device, || {
            let shaders = match existing_mod {
                Some(s) => s,
                None => crate::dxbc::Shaders::from_flat_wgsl(
                    device,
                    Some("runtime shader"),
                    &shader.program.wgsl,
                ),
            };
            let pipeline = shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("runtime shader"),
                    layout: Some(&layout.pipeline),
                    vertex_entry: Some(shader.program.entry_vertex),
                    vertex_buffers: &[],
                    primitive: rune_gpu::PrimitiveState::default(),
                    fragment_entry: Some(shader.program.entry_fragment),
                    fragment_constants: &[],
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                    cache: cache.as_deref(),
                },
            );
            (shaders, pipeline)
        })
        .map_err(|e| RuntimeShaderError::PipelineCompile(format!("{e:?}")))?;

        let (shaders, pipeline) = built;
        if !had_mod {
            if self.modules.len() >= MAX_CACHED_MODULES {
                if let Some((evict, _)) = self.modules.iter().enumerate().min_by_key(|(_, m)| m.last_used) {
                    self.modules.swap_remove(evict);
                }
            }
            self.modules.push(CachedModule { id: shader.id, shaders, last_used: now });
        }
        if self.pipelines.len() >= MAX_CACHED_PIPELINES {
            if let Some((evict, _)) = self.pipelines.iter().enumerate().min_by_key(|(_, p)| p.last_used) {
                self.pipelines.swap_remove(evict);
            }
        }
        let idx = self.pipelines.len();
        self.pipelines.push(CachedPipeline { id: shader.id, format, pipeline, last_used: now });
        Ok(idx)
    }

    fn ensure_dummy(&mut self, device: &rune_gpu::Device) {
        if self.dummy.is_some() {
            return;
        }
        let tex = rune_staging::OwnedTexture::from(device.create_texture(
            &rune_gpu::TextureDescriptor {
                label: Some("runtime shader dummy"),
                size: rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: rune_gpu::TextureFormat::Rgba8Unorm,
                usage: rune_gpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
        ));
        let view = tex.create_view(&Default::default());
        self.dummy = Some((tex, view));
    }

    fn ensure_scratch_slot(
        &mut self,
        device: &rune_gpu::Device,
        slot: usize,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
    ) {
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let cap = [max_dim, max_dim];
        let need = [size[0] as f32, size[1] as f32];
        while self.scratch.len() <= slot {
            let (tex, view) = crate::layer_blur::make_scratch_texture(
                device,
                format,
                "runtime shader child scratch",
                work_target_size(None, need, cap),
            );
            self.scratch.push((format, tex, view));
        }
        let have = (self.scratch[slot].0 == format)
            .then(|| [self.scratch[slot].1.width(), self.scratch[slot].1.height()]);
        let want = work_target_size(have, need, cap);
        if have != Some(want) {
            let (tex, view) = crate::layer_blur::make_scratch_texture(
                device,
                format,
                "runtime shader child scratch",
                want,
            );
            self.scratch[slot] = (format, tex, view);
        }
    }

    fn upload_staging(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue) -> u64 {
        let len = self.staging.len() as u64;
        let align = device.limits().min_uniform_buffer_offset_alignment;
        let stride = packed_uniform_stride(len, align);
        let fits = self
            .uniform_buf
            .as_ref()
            .is_some_and(|b| self.uniform_cursor.saturating_add(stride) <= b.size());
        if !fits {
            if let Some(old) = self.uniform_buf.take() {
                self.retired_uniforms.push(old);
            }
            let cap = stride.max(packed_uniform_stride(256, align) * 8);
            self.uniform_buf = Some(rune_staging::OwnedBuffer::from(device.create_buffer(
                &rune_gpu::BufferDescriptor {
                    label: Some("runtime shader uniforms"),
                    size: cap,
                    usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            )));
            self.uniform_cursor = 0;
        }
        let offset = self.uniform_cursor;
        if let Some(buf) = self.uniform_buf.as_ref() {
            queue.write_buffer(buf, offset, &self.staging);
        }
        self.uniform_cursor = offset + stride;
        offset
    }

    /// Encodes `shader` into `destination` (`size` device pixels starting at canvas `origin`).
    ///
    /// Unbound `uniform shader` children evaluate to transparent black. To bind
    /// [`RuntimeShaderChild::Paint`] inputs, call [`Self::encode_with_paint_shaders`].
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        shader: &RuntimeShader,
        children: &[(&str, RuntimeShaderChild<'_>)],
        destination: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        origin: [f32; 2],
    ) -> Result<(), RuntimeShaderError> {
        self.encode_inner(device, queue, encoder, shader, children, None, &[], true, destination, format, size, origin)
    }

    /// Encodes `shader` into `destination`, pre-rendering any [`RuntimeShaderChild::Paint`] inputs
    /// via `paint_pass`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_with_paint_shaders(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        shader: &RuntimeShader,
        children: &[(&str, RuntimeShaderChild<'_>)],
        paint_pass: &mut PaintShaderPass,
        images: &[GpuShaderImage<'_>],
        srgb: bool,
        destination: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        origin: [f32; 2],
    ) -> Result<(), RuntimeShaderError> {
        self.encode_inner(
            device, queue, encoder, shader, children, Some(paint_pass), images, srgb, destination, format, size, origin,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_inner(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        shader: &RuntimeShader,
        children: &[(&str, RuntimeShaderChild<'_>)],
        mut paint_pass: Option<&mut PaintShaderPass>,
        images: &[GpuShaderImage<'_>],
        srgb: bool,
        destination: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        origin: [f32; 2],
    ) -> Result<(), RuntimeShaderError> {
        let max_dim = device.limits().max_texture_dimension_2d;
        if size[0] == 0 || size[1] == 0 || size[0] > max_dim || size[1] > max_dim {
            return Err(RuntimeShaderError::InvalidSize(size));
        }
        let child_count = shader.program.children.len();
        let mut bound: [Option<RuntimeShaderChild<'_>>; MAX_CHILD_SHADERS] = [None; MAX_CHILD_SHADERS];
        for &(name, child) in children {
            let Some(meta) = shader.program.child(name) else {
                return Err(RuntimeShaderError::UnknownChild(name.to_owned()));
            };
            bound[meta.index as usize] = Some(child);
        }

        let pipe_idx = self.ensure_pipeline(device, shader, format)?;
        if child_count > 0 {
            self.ensure_dummy(device);
        }

        self.staging.clear();
        self.staging.extend_from_slice(&shader.uniform_bytes);
        let inv = shader.local_matrix.invert_rows_f32().unwrap_or([[0.0; 4]; 3]);
        let _ = shader.program.write_header(&mut self.staging, origin, inv);

        let mut scratch_map: [Option<usize>; MAX_CHILD_SHADERS] = [None; MAX_CHILD_SHADERS];
        let mut next_scratch = 0usize;
        const ID_ROWS: [[f32; 4]; 3] = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        for i in 0..child_count {
            match bound[i] {
                None => {
                    let _ = shader.program.write_child_meta(
                        &mut self.staging, i, ID_ROWS, [0, 0], [0.0, 0.0], 0, 0, 0, false,
                    );
                }
                Some(RuntimeShaderChild::Texture {
                    size: c_size,
                    origin: c_origin,
                    tile_x,
                    tile_y,
                    sampling,
                    local_matrix,
                    ..
                }) => {
                    if let Some(c_inv) = local_matrix.invert_rows_f32() {
                        let _ = shader.program.write_child_meta(
                            &mut self.staging,
                            i,
                            c_inv,
                            c_size,
                            c_origin,
                            tile_x.as_u32(),
                            tile_y.as_u32(),
                            sampling.as_u32(),
                            c_size[0] > 0 && c_size[1] > 0,
                        );
                    } else {
                        let _ = shader.program.write_child_meta(
                            &mut self.staging, i, [[0.0; 4]; 3], [0, 0], [0.0, 0.0], 0, 0, 0, false,
                        );
                    }
                }
                Some(RuntimeShaderChild::Paint(ps)) => {
                    let cname = &shader.program.children[i].name;
                    let Some(pp) = paint_pass.as_deref_mut() else {
                        return Err(RuntimeShaderError::ChildRenderFailed(cname.clone()));
                    };
                    let slot = next_scratch;
                    next_scratch += 1;
                    self.ensure_scratch_slot(device, slot, format, size);
                    let ok = pp.encode_shader(
                        device, queue, encoder, ps, images, &self.scratch[slot].2, format, size, origin, srgb,
                    );
                    if !ok {
                        return Err(RuntimeShaderError::ChildRenderFailed(cname.clone()));
                    }
                    scratch_map[i] = Some(slot);
                    let _ = shader.program.write_child_meta(
                        &mut self.staging,
                        i,
                        ID_ROWS,
                        size,
                        origin,
                        TileMode::Clamp.as_u32(),
                        TileMode::Clamp.as_u32(),
                        ShaderSampling::Linear.as_u32(),
                        true,
                    );
                }
            }
        }

        let u_offset = self.upload_staging(device, queue);
        let u_size = NonZeroU64::new(shader.program.uniform_buffer_bytes as u64);
        let Some(layout) = self.layouts[child_count].as_ref() else {
            return Err(RuntimeShaderError::Unavailable);
        };
        let Some(ubuf) = self.uniform_buf.as_ref() else {
            return Err(RuntimeShaderError::Unavailable);
        };
        let mut entries = Vec::with_capacity(1 + child_count);
        entries.push(rune_gpu::BindGroupEntry {
            binding: 0,
            resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                buffer: ubuf,
                offset: u_offset,
                size: u_size,
            }),
        });
        for i in 0..child_count {
            let view = if let Some(slot) = scratch_map[i] {
                &self.scratch[slot].2
            } else if let Some(RuntimeShaderChild::Texture { view, .. }) = bound[i] {
                view
            } else if let Some((_, dv)) = self.dummy.as_ref() {
                dv
            } else {
                return Err(RuntimeShaderError::Unavailable);
            };
            entries.push(rune_gpu::BindGroupEntry {
                binding: (1 + i) as u32,
                resource: rune_gpu::BindingResource::TextureView(view),
            });
        }
        let bg = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("runtime shader bind"),
            layout: &layout.bind,
            entries: &entries,
        });
        let pipeline = &self.pipelines[pipe_idx].pipeline;
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("runtime shader pass"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: destination,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
        pass.set_scissor_rect(0, 0, size[0], size[1]);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}
