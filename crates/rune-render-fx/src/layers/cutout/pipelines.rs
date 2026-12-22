//! Lazily compiled GPU pipelines (and DX12 precompiled `.dxbc` loading + ABI hashing) and
//! dynamic-offset uniform slab for inline leaf circular cutouts.

use std::mem::size_of;
use std::num::NonZeroU64;

use super::{InlineCutoutDraw, InlineCutoutUniforms, source};
use crate::{Blend, blend_state, metallib, pipelines::cache};

const INITIAL_CAPACITY: usize = 32;

/// Group 1 bind-group layout entries for inline leaf cutouts.
pub const fn bind_entries() -> [rune_gpu::BindGroupLayoutEntry; 1] {
    [rune_gpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: rune_gpu::ShaderStages::FRAGMENT,
        ty: rune_gpu::BindingType::Buffer {
            ty: rune_gpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: NonZeroU64::new(size_of::<InlineCutoutUniforms>() as u64),
        },
        count: None,
    }]
}

/// Pipeline ABI hash for inline leaf cutouts under Windfoil (group 0 Windfoil bindings + group 1
/// `bind_entries` + `uber_vertex_layout` + `uber_primitive`).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub const fn cutout_abi_hash() -> u64 {
    let group0 = crate::variant::windfoil_bind_entries();
    let group1 = bind_entries();
    metallib::multi_group_descriptor_hash(
        &[group0.as_slice(), group1.as_slice()],
        &metallib::uber_vertex_layout(),
        metallib::uber_primitive(),
        0,
    )
}

/// Compiles the inline cutout leaf pipeline directly from WGSL (bypassing DXBC), for `regen_dxbc`.
pub(crate) fn compile_wgsl_now(
    device: &rune_gpu::Device,
    bind_layout: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) {
    let cutout_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("inline cutout bind layout"),
        entries: &bind_entries(),
    });
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("inline cutout leaf"),
        bind_group_layouts: &[Some(bind_layout), Some(&cutout_layout)],
        immediate_size: 0,
    });
    let wgsl = source();
    let shaders = crate::dxbc::Shaders::from_effect_wgsl(device, Some("inline cutout leaf"), &wgsl);
    let _ = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("inline cutout leaf"),
            layout: Some(&layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[Some(metallib::uber_vertex_layout())],
            primitive: metallib::uber_primitive(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(rune_gpu::ColorTargetState {
                format,
                blend: Some(blend_state(Blend::SourceOver)),
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    );
}

fn make_uniform_slab(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    stride: u32,
    capacity: usize,
) -> (rune_staging::OwnedBuffer, rune_gpu::BindGroup) {
    let size =
        (u64::from(stride) * capacity.max(1) as u64).max(size_of::<InlineCutoutUniforms>() as u64);
    let buffer = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("inline cutout uniforms"),
        size,
        usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    let bind_group = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("inline cutout bind group"),
        layout,
        entries: &[rune_gpu::BindGroupEntry {
            binding: 0,
            resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(size_of::<InlineCutoutUniforms>() as u64),
            }),
        }],
    });
    (buffer, bind_group)
}

/// Lazily compiled per-format pipelines and dynamic-offset uniform slab for inline leaf cutouts.
pub struct InlineCutoutPipelines {
    uber_key: Option<cache::UberKey>,
    layout: rune_gpu::PipelineLayout,
    cutout_layout: rune_gpu::BindGroupLayout,
    shader: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    shaders_precompiled: bool,
    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    last_built_precompiled: bool,
    entries: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    stride: u32,
    capacity: usize,
    uniforms: rune_staging::OwnedBuffer,
    pub bind_group: rune_gpu::BindGroup,
    upload_meta: crate::layers::descriptor::SlotMeta,
    shrink_pending: bool,
    #[cfg(feature = "media")]
    pub(super) media_before: Vec<u32>,
}

impl InlineCutoutPipelines {
    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.size()
    }

    pub fn new(device: &rune_gpu::Device, bind_layout: &rune_gpu::BindGroupLayout) -> Self {
        Self::new_with_key(device, bind_layout, None)
    }

    pub fn new_with_key(
        device: &rune_gpu::Device,
        bind_layout: &rune_gpu::BindGroupLayout,
        uber_key: Option<cache::UberKey>,
    ) -> Self {
        rune_gpu::register_effects_metallib();
        let cutout_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("inline cutout bind layout"),
            entries: &bind_entries(),
        });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("inline cutout leaf"),
            bind_group_layouts: &[Some(bind_layout), Some(&cutout_layout)],
            immediate_size: 0,
        });
        let align = device.limits().min_uniform_buffer_offset_alignment.max(1);
        let stride = (size_of::<InlineCutoutUniforms>() as u32).next_multiple_of(align);
        let capacity = INITIAL_CAPACITY;
        let (uniforms, bind_group) = make_uniform_slab(device, &cutout_layout, stride, capacity);
        Self {
            uber_key,
            layout,
            cutout_layout,
            shader: None,
            #[cfg(target_os = "windows")]
            shaders_precompiled: false,
            #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
            last_built_precompiled: false,
            entries: Vec::new(),
            stride,
            capacity,
            uniforms,
            bind_group,
            upload_meta: crate::layers::descriptor::SlotMeta::new(),
            shrink_pending: false,
            #[cfg(feature = "media")]
            media_before: Vec::new(),
        }
    }

    #[inline]
    pub fn forget_descriptors(&mut self) {
        self.upload_meta.invalidate();
    }

    #[inline]
    pub fn is_confirmed_for(&self, ctx: crate::layers::descriptor::DescriptorCtx) -> bool {
        self.upload_meta.is_confirmed_for(ctx)
    }

    pub fn drop_shader_module(&mut self) {
        self.shader = None;
        #[cfg(target_os = "windows")]
        {
            self.shaders_precompiled = false;
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_shader_module(&self) -> bool {
        self.shader.is_some()
    }

    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    pub fn used_precompiled_dxbc(&self) -> bool {
        self.last_built_precompiled
    }

    fn ensure_shaders(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.shader.is_some() {
            return;
        }
        let wgsl = source();
        #[cfg(target_os = "windows")]
        let precompiled = if format != rune_gpu::TextureFormat::Rgba8Snorm
            && matches!(
                self.uber_key,
                Some(cache::UberKey::Windfoil { precompiled: true })
            ) {
            crate::dxbc::cutout(device, &wgsl)
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let (precompiled, _, _) = (None::<crate::dxbc::Shaders>, format, self.uber_key);
        #[cfg(target_os = "windows")]
        {
            self.shaders_precompiled = precompiled.is_some();
        }
        #[allow(
            clippy::unnecessary_literal_unwrap,
            reason = "off Windows there is no precompiled bytecode, so the option is a literal None"
        )]
        let shaders = precompiled.unwrap_or_else(|| {
            crate::dxbc::Shaders::from_effect_wgsl(device, Some("inline cutout leaf"), &wgsl)
        });
        self.shader = Some(shaders);
    }

    pub fn ensure(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.entries.iter().any(|(f, _)| *f == format) {
            return;
        }
        self.ensure_shaders(device, format);
        let pipeline_cache = cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("inline cutout leaf"),
                    layout: Some(&self.layout),
                    vertex_entry: Some("vs"),
                    vertex_buffers: &[Some(metallib::uber_vertex_layout())],
                    primitive: metallib::uber_primitive(),
                    fragment_entry: Some("fs"),
                    fragment_constants: &[],
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: Some(blend_state(Blend::SourceOver)),
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            )
        };
        #[cfg(target_os = "windows")]
        if self.shaders_precompiled {
            let shaders = self.shader.as_ref().expect("inline cutout shaders ensured");
            if let Some(pipeline) =
                crate::dxbc::checked(device, "inline cutout leaf", "compiling WGSL", || {
                    make(shaders)
                })
            {
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    self.last_built_precompiled = true;
                }
                cache::note_pipeline_compiled(device);
                self.entries.push((format, pipeline));
                return;
            }
            let wgsl = source();
            self.shader = Some(crate::dxbc::Shaders::from_effect_wgsl(
                device,
                Some("inline cutout leaf"),
                &wgsl,
            ));
            self.shaders_precompiled = false;
        }
        #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
        {
            self.last_built_precompiled = false;
        }
        let pipeline = make(self.shader.as_ref().expect("inline cutout shaders ensured"));
        cache::note_pipeline_compiled(device);
        self.entries.push((format, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        self.ensure(device, format);
    }

    pub fn upload(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        draws: &[InlineCutoutDraw],
        ctx: crate::layers::descriptor::DescriptorCtx,
        commit: &mut crate::layers::descriptor::DescriptorCommit,
    ) {
        self.upload_with_shrink(device, staging, draws, ctx, commit, true);
    }

    pub(crate) fn upload_with_shrink(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        draws: &[InlineCutoutDraw],
        ctx: crate::layers::descriptor::DescriptorCtx,
        commit: &mut crate::layers::descriptor::DescriptorCommit,
        allow_shrink: bool,
    ) {
        if draws.is_empty() {
            return;
        }
        let target = if draws.len() > self.capacity {
            draws.len().next_power_of_two().max(INITIAL_CAPACITY)
        } else if !allow_shrink || ctx.device_lost {
            if !allow_shrink {
                self.mark_shrink_pending();
            }
            self.capacity
        } else if self.shrink_pending {
            crate::backdrop_blur::plan::pending_uniform_slab_capacity(
                draws.len(),
                self.capacity,
                INITIAL_CAPACITY,
            )
        } else {
            crate::backdrop_blur::plan::shrink_uniform_slab_capacity(
                draws.len(),
                self.capacity,
                INITIAL_CAPACITY,
            )
        };
        let keep_pending = self.shrink_pending && !allow_shrink && target > self.capacity;
        if target != self.capacity {
            self.replace_slab(device, target);
            if keep_pending {
                self.shrink_pending = true;
            }
        } else if allow_shrink && !ctx.device_lost {
            self.shrink_pending = false;
        }
        for (idx, draw) in draws.iter().enumerate() {
            let u = draw.to_uniforms();
            let offset = u64::from(self.stride) * (idx as u64);
            staging.write_buffer(&self.uniforms, offset, bytemuck::bytes_of(&u));
        }
        if !ctx.device_lost {
            self.upload_meta.stage_new_value(ctx);
            self.upload_meta.record_flushed_write(ctx, commit);
        } else {
            self.upload_meta.invalidate();
        }
    }

    #[inline]
    pub fn get(&self, format: rune_gpu::TextureFormat) -> Option<&rune_gpu::RenderPipeline> {
        self.entries
            .iter()
            .find(|(f, _)| *f == format)
            .map(|(_, p)| p)
    }

    #[inline]
    pub(crate) fn is_oversized(&self) -> bool {
        self.capacity > INITIAL_CAPACITY
    }

    #[inline]
    pub(crate) fn mark_shrink_pending(&mut self) {
        if self.capacity > INITIAL_CAPACITY {
            self.shrink_pending = true;
        }
    }

    fn replace_slab(&mut self, device: &rune_gpu::Device, new_cap: usize) {
        let (uniforms, bind_group) =
            make_uniform_slab(device, &self.cutout_layout, self.stride, new_cap);
        self.uniforms = uniforms;
        self.bind_group = bind_group;
        self.capacity = new_cap;
        self.shrink_pending = false;
        self.upload_meta.on_new_buffer();
        self.upload_meta.reset();
    }

    pub(crate) fn shrink_to_initial(&mut self, device: &rune_gpu::Device) {
        #[cfg(feature = "media")]
        crate::layers::drop_shadow::clear_media_before(&mut self.media_before);
        if self.capacity <= INITIAL_CAPACITY {
            self.shrink_pending = false;
            return;
        }
        self.replace_slab(device, INITIAL_CAPACITY);
    }

    #[inline]
    pub fn dynamic_offset(&self, idx: usize) -> u32 {
        (idx as u32) * self.stride
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn capacity(&self) -> usize { self.capacity }
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn shrink_pending(&self) -> bool { self.shrink_pending }
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn uniform_handle(&self) -> rune_gpu::Buffer { self.uniforms.clone_handle() }
}
