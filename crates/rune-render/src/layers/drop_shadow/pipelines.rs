//! Lazy GPU pipelines (and DX12 precompiled `.dxbc` loading + ABI hashing) and shared dynamic
//! uniform slabs for alpha-cast drop shadows.

use std::mem::size_of;
use std::num::NonZeroU64;

use super::{
    ALPHA_BLUR_WGSL, DropShadowBlurUniforms, DropShadowCompositeUniforms,
    MAX_DROP_SHADOW_BLUR_SLOTS, composite_source,
};
use crate::{BlendMode, blend_mode_state, metallib, pipelines::cache};

/// Standalone group 0 bind-group layout entries for the drop-shadow `R8Unorm` alpha blur pass.
pub const fn blur_bind_entries() -> [wgpu::BindGroupLayoutEntry; 3] {
    [
        wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: NonZeroU64::new(size_of::<DropShadowBlurUniforms>() as u64),
            },
            count: None,
        },
    ]
}

const fn comp_tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

/// Group 1 bind-group layout entries for the drop-shadow composite pass.
pub const fn composite_bind_entries() -> [wgpu::BindGroupLayoutEntry; 6] {
    [
        wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: NonZeroU64::new(size_of::<DropShadowCompositeUniforms>() as u64),
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        },
        comp_tex_entry(2),
        comp_tex_entry(3),
        comp_tex_entry(4),
        comp_tex_entry(5),
    ]
}

/// Pipeline ABI hash for the drop-shadow `R8Unorm` alpha blur pass (standalone group 0, fullscreen triangle).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub const fn drop_shadow_alpha_blur_abi_hash() -> u64 {
    const EMPTY_VERTEX: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: 0,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[],
    };
    const FULLSCREEN_PRIM: wgpu::PrimitiveState = wgpu::PrimitiveState {
        topology: wgpu::PrimitiveTopology::TriangleList,
        strip_index_format: None,
        front_face: wgpu::FrontFace::Ccw,
        cull_mode: None,
        unclipped_depth: false,
        polygon_mode: wgpu::PolygonMode::Fill,
        conservative: false,
    };
    let group0 = blur_bind_entries();
    metallib::multi_group_descriptor_hash(&[group0.as_slice()], &EMPTY_VERTEX, FULLSCREEN_PRIM, 0)
}

/// Pipeline ABI hash for the drop-shadow composite pass under Windfoil (group 0 Windfoil bindings
/// + group 1 `composite_bind_entries` + `uber_vertex_layout` + `uber_primitive`).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub const fn drop_shadow_composite_abi_hash() -> u64 {
    let group0 = crate::variant::windfoil_bind_entries();
    let group1 = composite_bind_entries();
    metallib::multi_group_descriptor_hash(
        &[group0.as_slice(), group1.as_slice()],
        &metallib::uber_vertex_layout(),
        metallib::uber_primitive(),
        0,
    )
}

/// Compiles the drop-shadow alpha blur pass directly from WGSL (bypassing DXBC), for `regen_dxbc`.
pub(crate) fn compile_blur_wgsl_now(device: &wgpu::Device) {
    let blur_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("drop shadow blur bind layout"),
        entries: &blur_bind_entries(),
    });
    let blur_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("drop shadow blur"),
        bind_group_layouts: &[Some(&blur_bind_layout)],
        immediate_size: 0,
    });
    let shaders =
        crate::dxbc::Shaders::from_wgsl(device, Some("drop shadow alpha blur"), ALPHA_BLUR_WGSL);
    let _ = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("drop shadow alpha blur"),
            layout: Some(&blur_pipeline_layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[],
            primitive: wgpu::PrimitiveState::default(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::R8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    );
}

/// Compiles the drop-shadow composite pass directly from WGSL (bypassing DXBC), for `regen_dxbc`.
pub(crate) fn compile_composite_wgsl_now(
    device: &wgpu::Device,
    base_bind_layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) {
    let comp_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("drop shadow composite bind layout"),
        entries: &composite_bind_entries(),
    });
    let comp_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("drop shadow composite"),
        bind_group_layouts: &[Some(base_bind_layout), Some(&comp_bind_layout)],
        immediate_size: 0,
    });
    let wgsl = composite_source();
    let shaders = crate::dxbc::Shaders::from_wgsl(device, Some("drop shadow composite"), &wgsl);
    let _ = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("drop shadow composite"),
            layout: Some(&comp_pipeline_layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[Some(metallib::uber_vertex_layout())],
            primitive: metallib::uber_primitive(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(blend_mode_state(BlendMode::Normal)),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    );
}

pub(super) fn make_r8_texture(
    device: &wgpu::Device,
    label: &'static str,
    size: [u32; 2],
) -> (rune_staging::OwnedTexture, wgpu::TextureView) {
    let texture =
        rune_staging::OwnedTexture::from(device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: size[0].max(1),
                height: size[1].max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
    let view = texture.create_view(&Default::default());
    (texture, view)
}

pub(super) fn make_accum_texture(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    size: [u32; 2],
) -> (rune_staging::OwnedTexture, wgpu::TextureView) {
    let texture =
        rune_staging::OwnedTexture::from(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("drop shadow accum"),
            size: wgpu::Extent3d {
                width: size[0].max(1),
                height: size[1].max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
    let view = texture.create_view(&Default::default());
    (texture, view)
}

fn make_uniform_buffer(
    device: &wgpu::Device,
    label: &'static str,
    stride: u32,
    capacity: usize,
) -> rune_staging::OwnedBuffer {
    rune_staging::OwnedBuffer::from(device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: u64::from(stride) * (capacity.max(1) as u64),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }))
}

/// Lazy GPU pipelines and shared dynamic uniform slabs for drop shadows.
pub struct DropShadowPipelines {
    uber_key: Option<cache::UberKey>,
    blur_bind_layout: wgpu::BindGroupLayout,
    blur_pipeline_layout: wgpu::PipelineLayout,
    blur_shader: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    blur_precompiled: bool,
    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    blur_built_precompiled: bool,
    pub(super) blur_pipeline: Option<wgpu::RenderPipeline>,
    pub(super) blur_stride: u32,
    blur_capacity: usize,
    pub(super) blur_uniforms: rune_staging::OwnedBuffer,
    pub(super) blur_slab_gen: u64,

    comp_bind_layout: wgpu::BindGroupLayout,
    comp_pipeline_layout: wgpu::PipelineLayout,
    comp_shader: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    comp_precompiled: bool,
    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    comp_built_precompiled: bool,
    comp_entries: Vec<(wgpu::TextureFormat, BlendMode, wgpu::RenderPipeline)>,
    pub(super) comp_stride: u32,
    comp_capacity: usize,
    pub(super) comp_uniforms: rune_staging::OwnedBuffer,
    pub(super) comp_slab_gen: u64,

    linear_sampler: wgpu::Sampler,
    pub(super) dummy_r8: rune_staging::OwnedTexture,
    pub(super) dummy_view: wgpu::TextureView,
    pub(super) zero_blur_composite_bind: Option<(u64, wgpu::BindGroup)>,
}

impl DropShadowPipelines {
    pub fn new(device: &wgpu::Device, base_bind_layout: &wgpu::BindGroupLayout) -> Self {
        Self::new_with_key(device, base_bind_layout, None)
    }

    pub fn new_with_key(
        device: &wgpu::Device,
        base_bind_layout: &wgpu::BindGroupLayout,
        uber_key: Option<cache::UberKey>,
    ) -> Self {
        rune_gpu::register_effects_metallib();
        let align = device.limits().min_uniform_buffer_offset_alignment.max(1);
        let blur_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("drop shadow blur bind layout"),
            entries: &blur_bind_entries(),
        });
        let blur_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("drop shadow blur"),
            bind_group_layouts: &[Some(&blur_bind_layout)],
            immediate_size: 0,
        });
        let blur_stride = (size_of::<DropShadowBlurUniforms>() as u32).next_multiple_of(align);
        let blur_capacity = 16;
        let blur_uniforms = make_uniform_buffer(
            device,
            "drop shadow blur uniforms",
            blur_stride,
            blur_capacity,
        );

        let comp_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("drop shadow composite bind layout"),
            entries: &composite_bind_entries(),
        });
        let comp_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("drop shadow composite"),
            bind_group_layouts: &[Some(base_bind_layout), Some(&comp_bind_layout)],
            immediate_size: 0,
        });
        let comp_stride = (size_of::<DropShadowCompositeUniforms>() as u32).next_multiple_of(align);
        let comp_capacity = 8;
        let comp_uniforms = make_uniform_buffer(
            device,
            "drop shadow composite uniforms",
            comp_stride,
            comp_capacity,
        );

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("drop shadow linear sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (dummy_r8, dummy_view) = make_r8_texture(device, "drop shadow dummy r8", [1, 1]);

        Self {
            uber_key,
            blur_bind_layout,
            blur_pipeline_layout,
            blur_shader: None,
            #[cfg(target_os = "windows")]
            blur_precompiled: false,
            #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
            blur_built_precompiled: false,
            blur_pipeline: None,
            blur_stride,
            blur_capacity,
            blur_uniforms,
            blur_slab_gen: 1,
            comp_bind_layout,
            comp_pipeline_layout,
            comp_shader: None,
            #[cfg(target_os = "windows")]
            comp_precompiled: false,
            #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
            comp_built_precompiled: false,
            comp_entries: Vec::new(),
            comp_stride,
            comp_capacity,
            comp_uniforms,
            comp_slab_gen: 1,
            linear_sampler,
            dummy_r8,
            dummy_view,
            zero_blur_composite_bind: None,
        }
    }

    pub fn drop_shader_modules(&mut self) {
        self.blur_shader = None;
        self.comp_shader = None;
        #[cfg(target_os = "windows")]
        {
            self.blur_precompiled = false;
            self.comp_precompiled = false;
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_shader_modules(&self) -> (bool, bool) {
        (self.blur_shader.is_some(), self.comp_shader.is_some())
    }

    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    pub fn used_precompiled_dxbc(&self) -> (bool, bool) {
        (self.blur_built_precompiled, self.comp_built_precompiled)
    }

    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.blur_uniforms
            .size()
            .saturating_add(self.comp_uniforms.size())
    }

    fn ensure_blur_shaders(&mut self, device: &wgpu::Device) {
        if self.blur_shader.is_some() {
            return;
        }
        #[cfg(target_os = "windows")]
        let precompiled = crate::dxbc::drop_shadow_alpha_blur(device, ALPHA_BLUR_WGSL);
        #[cfg(not(target_os = "windows"))]
        let precompiled: Option<crate::dxbc::Shaders> = None;
        #[cfg(target_os = "windows")]
        {
            self.blur_precompiled = precompiled.is_some();
        }
        #[allow(
            clippy::unnecessary_literal_unwrap,
            reason = "off Windows there is no precompiled bytecode, so the option is a literal None"
        )]
        let shaders = precompiled.unwrap_or_else(|| {
            crate::dxbc::Shaders::from_wgsl(device, Some("drop shadow alpha blur"), ALPHA_BLUR_WGSL)
        });
        self.blur_shader = Some(shaders);
    }

    pub fn ensure_blur_pipeline(&mut self, device: &wgpu::Device) {
        if self.blur_pipeline.is_some() {
            return;
        }
        self.ensure_blur_shaders(device);
        let pipeline_cache = cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("drop shadow alpha blur"),
                    layout: Some(&self.blur_pipeline_layout),
                    vertex_entry: Some("vs"),
                    vertex_buffers: &[],
                    primitive: wgpu::PrimitiveState::default(),
                    fragment_entry: Some("fs"),
                    fragment_constants: &[],
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::R8Unorm,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            )
        };
        #[cfg(target_os = "windows")]
        if self.blur_precompiled {
            let shaders = self
                .blur_shader
                .as_ref()
                .expect("drop shadow blur shaders ensured");
            if let Some(pipeline) =
                crate::dxbc::checked(device, "drop shadow alpha blur", "compiling WGSL", || {
                    make(shaders)
                })
            {
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    self.blur_built_precompiled = true;
                }
                cache::note_pipeline_compiled(device);
                self.blur_pipeline = Some(pipeline);
                return;
            }
            self.blur_shader = Some(crate::dxbc::Shaders::from_wgsl(
                device,
                Some("drop shadow alpha blur"),
                ALPHA_BLUR_WGSL,
            ));
            self.blur_precompiled = false;
        }
        #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
        {
            self.blur_built_precompiled = false;
        }
        let pipeline = make(
            self.blur_shader
                .as_ref()
                .expect("drop shadow blur shaders ensured"),
        );
        cache::note_pipeline_compiled(device);
        self.blur_pipeline = Some(pipeline);
    }

    fn ensure_comp_shaders(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.comp_shader.is_some() {
            return;
        }
        let wgsl = composite_source();
        #[cfg(target_os = "windows")]
        let precompiled = if format != wgpu::TextureFormat::Rgba8Snorm
            && matches!(
                self.uber_key,
                Some(cache::UberKey::Windfoil { precompiled: true })
            ) {
            crate::dxbc::drop_shadow_composite(device, &wgsl)
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let (precompiled, _, _) = (None::<crate::dxbc::Shaders>, format, self.uber_key);
        #[cfg(target_os = "windows")]
        {
            self.comp_precompiled = precompiled.is_some();
        }
        #[allow(
            clippy::unnecessary_literal_unwrap,
            reason = "off Windows there is no precompiled bytecode, so the option is a literal None"
        )]
        let shaders = precompiled.unwrap_or_else(|| {
            crate::dxbc::Shaders::from_wgsl(device, Some("drop shadow composite"), &wgsl)
        });
        self.comp_shader = Some(shaders);
    }

    pub fn ensure_composite(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        blend: BlendMode,
    ) {
        if self
            .comp_entries
            .iter()
            .any(|(f, b, _)| *f == format && *b == blend)
        {
            return;
        }
        self.ensure_comp_shaders(device, format);
        let pipeline_cache = cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("drop shadow composite"),
                    layout: Some(&self.comp_pipeline_layout),
                    vertex_entry: Some("vs"),
                    vertex_buffers: &[Some(metallib::uber_vertex_layout())],
                    primitive: metallib::uber_primitive(),
                    fragment_entry: Some("fs"),
                    fragment_constants: &[],
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend_mode_state(blend)),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            )
        };
        #[cfg(target_os = "windows")]
        if self.comp_precompiled {
            let shaders = self
                .comp_shader
                .as_ref()
                .expect("drop shadow composite shaders ensured");
            if let Some(pipeline) =
                crate::dxbc::checked(device, "drop shadow composite", "compiling WGSL", || {
                    make(shaders)
                })
            {
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    self.comp_built_precompiled = true;
                }
                cache::note_pipeline_compiled(device);
                self.comp_entries.push((format, blend, pipeline));
                return;
            }
            let wgsl = composite_source();
            self.comp_shader = Some(crate::dxbc::Shaders::from_wgsl(
                device,
                Some("drop shadow composite"),
                &wgsl,
            ));
            self.comp_precompiled = false;
        }
        #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
        {
            self.comp_built_precompiled = false;
        }
        let pipeline = make(
            self.comp_shader
                .as_ref()
                .expect("drop shadow composite shaders ensured"),
        );
        cache::note_pipeline_compiled(device);
        self.comp_entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 1;
        for &(_, m, _) in &self.comp_entries {
            if !modes[..len].contains(&m) {
                modes[len] = m;
                len += 1;
            }
        }
        for &mode in &modes[..len] {
            self.ensure_composite(device, format, mode);
        }
    }

    #[inline]
    pub fn get_composite(
        &self,
        format: wgpu::TextureFormat,
        blend: BlendMode,
    ) -> Option<&wgpu::RenderPipeline> {
        self.comp_entries
            .iter()
            .find(|(f, b, _)| *f == format && *b == blend)
            .map(|(_, _, p)| p)
    }

    pub(super) fn ensure_blur_capacity(&mut self, device: &wgpu::Device, needed: usize) {
        if needed > self.blur_capacity {
            let new_cap = needed.next_power_of_two();
            self.blur_uniforms = make_uniform_buffer(
                device,
                "drop shadow blur uniforms",
                self.blur_stride,
                new_cap,
            );
            self.blur_capacity = new_cap;
            self.blur_slab_gen = self.blur_slab_gen.wrapping_add(1);
        }
    }

    pub(super) fn ensure_comp_capacity(&mut self, device: &wgpu::Device, needed: usize) {
        if needed > self.comp_capacity {
            let new_cap = needed.next_power_of_two();
            self.comp_uniforms = make_uniform_buffer(
                device,
                "drop shadow composite uniforms",
                self.comp_stride,
                new_cap,
            );
            self.comp_capacity = new_cap;
            self.comp_slab_gen = self.comp_slab_gen.wrapping_add(1);
        }
    }

    pub(super) fn make_blur_bind(
        &self,
        device: &wgpu::Device,
        label: &'static str,
        view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.blur_bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.blur_uniforms,
                        offset: 0,
                        size: NonZeroU64::new(size_of::<DropShadowBlurUniforms>() as u64),
                    }),
                },
            ],
        })
    }

    pub(super) fn make_composite_bind(
        &self,
        device: &wgpu::Device,
        views: [&wgpu::TextureView; MAX_DROP_SHADOW_BLUR_SLOTS],
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("drop shadow composite bind"),
            layout: &self.comp_bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.comp_uniforms,
                        offset: 0,
                        size: NonZeroU64::new(size_of::<DropShadowCompositeUniforms>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(views[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(views[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(views[2]),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(views[3]),
                },
            ],
        })
    }

    #[inline]
    pub(super) fn blur_offset(&self, idx: usize) -> u32 {
        (idx as u32) * self.blur_stride
    }

    #[inline]
    pub(super) fn comp_offset(&self, idx: usize) -> u32 {
        (idx as u32) * self.comp_stride
    }
}
