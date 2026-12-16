//! Lazily compiled GPU pipelines (and DX12 precompiled `.dxbc` loading + ABI hashing) for
//! `ScrollFade::blur` Pass 1 (fade-axis strip blur) and Pass 2 (cross-axis blur + fade composite).

use std::mem::size_of;
use std::num::NonZeroU64;

use super::super::*;
use super::{ScrollFadeBlurUniforms, composite_source, pass1_source};

/// Standalone group 0 bind-group layout entries for `ScrollFade::blur` Pass 1.
pub const fn pass1_bind_entries() -> [rune_gpu::BindGroupLayoutEntry; 3] {
    [
        rune_gpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Texture {
                sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                view_dimension: rune_gpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
        rune_gpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
            count: None,
        },
        rune_gpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Buffer {
                ty: rune_gpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: NonZeroU64::new(size_of::<ScrollFadeBlurUniforms>() as u64),
            },
            count: None,
        },
    ]
}

/// Group 1 bind-group layout entries for `ScrollFade::blur` Pass 2 composite.
pub const fn pass2_bind_entries() -> [rune_gpu::BindGroupLayoutEntry; 1] {
    [rune_gpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: rune_gpu::ShaderStages::FRAGMENT,
        ty: rune_gpu::BindingType::Buffer {
            ty: rune_gpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(size_of::<ScrollFadeBlurUniforms>() as u64),
        },
        count: None,
    }]
}

/// Pipeline ABI hash for `ScrollFade::blur` Pass 1 (standalone group 0, fullscreen triangle).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub const fn scroll_fade_blur_pass1_abi_hash() -> u64 {
    const EMPTY_VERTEX: rune_gpu::VertexBufferLayout<'static> = rune_gpu::VertexBufferLayout {
        array_stride: 0,
        step_mode: rune_gpu::VertexStepMode::Vertex,
        attributes: &[],
    };
    const FULLSCREEN_PRIM: rune_gpu::PrimitiveState = rune_gpu::PrimitiveState {
        topology: rune_gpu::PrimitiveTopology::TriangleList,
        strip_index_format: None,
        front_face: rune_gpu::FrontFace::Ccw,
        cull_mode: None,
        unclipped_depth: false,
        polygon_mode: rune_gpu::PolygonMode::Fill,
        conservative: false,
    };
    let group0 = pass1_bind_entries();
    crate::metallib::multi_group_descriptor_hash(&[group0.as_slice()], &EMPTY_VERTEX, FULLSCREEN_PRIM, 0)
}

/// Pipeline ABI hash for `ScrollFade::blur` Pass 2 composite under Windfoil (group 0 Windfoil
/// bindings + group 1 `pass2_bind_entries` + `uber_vertex_layout` + `uber_primitive`).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub const fn scroll_fade_blur_composite_abi_hash() -> u64 {
    let group0 = crate::variant::windfoil_bind_entries();
    let group1 = pass2_bind_entries();
    crate::metallib::multi_group_descriptor_hash(
        &[group0.as_slice(), group1.as_slice()],
        &crate::metallib::uber_vertex_layout(),
        crate::metallib::uber_primitive(),
        0,
    )
}

/// Compiles `ScrollFade::blur` Pass 1 directly from WGSL (bypassing DXBC), for `regen_dxbc`.
pub(crate) fn compile_pass1_wgsl_now(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
    let pass1_bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("scroll fade blur pass1"),
        entries: &pass1_bind_entries(),
    });
    let pass1_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("scroll fade blur pass1"),
        bind_group_layouts: &[Some(&pass1_bind_layout)],
        immediate_size: 0,
    });
    let wgsl = pass1_source();
    let shaders = crate::dxbc::Shaders::from_effect_wgsl(device, Some("scroll fade blur pass1"), &wgsl);
    let _ = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("scroll fade blur pass1"),
            layout: Some(&pass1_layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[],
            primitive: rune_gpu::PrimitiveState::default(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(rune_gpu::ColorTargetState {
                format,
                blend: None,
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    );
}

/// Compiles `ScrollFade::blur` Pass 2 composite directly from WGSL (bypassing DXBC), for `regen_dxbc`.
pub(crate) fn compile_composite_wgsl_now(
    device: &rune_gpu::Device,
    bind_layout: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) {
    let pass2_uniform_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("scroll fade blur pass2"),
        entries: &pass2_bind_entries(),
    });
    let pass2_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("scroll fade blur composite"),
        bind_group_layouts: &[Some(bind_layout), Some(&pass2_uniform_layout)],
        immediate_size: 0,
    });
    let wgsl = composite_source();
    let shaders = crate::dxbc::Shaders::from_effect_wgsl(device, Some("scroll fade blur composite"), &wgsl);
    let _ = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("scroll fade blur composite"),
            layout: Some(&pass2_layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[Some(super::super::super::metallib::uber_vertex_layout())],
            primitive: super::super::super::metallib::uber_primitive(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(rune_gpu::ColorTargetState {
                format,
                blend: Some(super::super::super::blend_mode_state(BlendMode::Normal)),
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    );
}

/// Lazily compiled pipelines for Pass 1 (fade-axis blur into `layer_format`) and Pass 2
/// (cross-axis blur + alpha fade composite into `(format, blend_mode)`).
pub struct ScrollFadeBlurPipelines {
    uber_key: crate::pipelines::cache::UberKey,
    pub pass1_bind_layout: rune_gpu::BindGroupLayout,
    pass1_layout: rune_gpu::PipelineLayout,
    pass1_shader: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    pass1_precompiled: bool,
    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    pass1_built_precompiled: bool,
    pass1_entries: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    pub pass2_uniform_layout: rune_gpu::BindGroupLayout,
    pass2_layout: rune_gpu::PipelineLayout,
    pass2_shader: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    pass2_precompiled: bool,
    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    pass2_built_precompiled: bool,
    pass2_entries: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
}

impl ScrollFadeBlurPipelines {
    pub fn new(
        device: &rune_gpu::Device,
        bind_layout: &rune_gpu::BindGroupLayout,
        uber_key: crate::pipelines::cache::UberKey,
    ) -> Self {
        rune_gpu::register_effects_metallib();
        let pass1_bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("scroll fade blur pass1"),
            entries: &pass1_bind_entries(),
        });
        let pass1_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("scroll fade blur pass1"),
            bind_group_layouts: &[Some(&pass1_bind_layout)],
            immediate_size: 0,
        });

        let pass2_uniform_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("scroll fade blur pass2"),
            entries: &pass2_bind_entries(),
        });
        let pass2_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("scroll fade blur composite"),
            bind_group_layouts: &[Some(bind_layout), Some(&pass2_uniform_layout)],
            immediate_size: 0,
        });

        Self {
            uber_key,
            pass1_bind_layout,
            pass1_layout,
            pass1_shader: None,
            #[cfg(target_os = "windows")]
            pass1_precompiled: false,
            #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
            pass1_built_precompiled: false,
            pass1_entries: Vec::new(),
            pass2_uniform_layout,
            pass2_layout,
            pass2_shader: None,
            #[cfg(target_os = "windows")]
            pass2_precompiled: false,
            #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
            pass2_built_precompiled: false,
            pass2_entries: Vec::new(),
        }
    }

    pub fn drop_shader_modules(&mut self) {
        self.pass1_shader = None;
        self.pass2_shader = None;
        #[cfg(target_os = "windows")]
        {
            self.pass1_precompiled = false;
            self.pass2_precompiled = false;
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_shader_modules(&self) -> (bool, bool) {
        (self.pass1_shader.is_some(), self.pass2_shader.is_some())
    }

    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    pub fn used_precompiled_dxbc(&self) -> (bool, bool) {
        (self.pass1_built_precompiled, self.pass2_built_precompiled)
    }

    fn ensure_pass1_shaders(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.pass1_shader.is_some() {
            return;
        }
        let wgsl = pass1_source();
        #[cfg(target_os = "windows")]
        let precompiled = if format != rune_gpu::TextureFormat::Rgba8Snorm {
            crate::dxbc::scroll_fade_blur_pass1(device, &wgsl)
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let (precompiled, _) = (None::<crate::dxbc::Shaders>, format);
        #[cfg(target_os = "windows")]
        {
            self.pass1_precompiled = precompiled.is_some();
        }
        #[allow(
            clippy::unnecessary_literal_unwrap,
            reason = "off Windows there is no precompiled bytecode, so the option is a literal None"
        )]
        let shaders = precompiled.unwrap_or_else(|| {
            crate::dxbc::Shaders::from_effect_wgsl(device, Some("scroll fade blur pass1"), &wgsl)
        });
        self.pass1_shader = Some(shaders);
    }

    pub fn ensure_pass1(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.pass1_entries.iter().any(|(f, _)| *f == format) {
            return;
        }
        self.ensure_pass1_shaders(device, format);
        let pipeline_cache = super::super::super::pipelines::cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("scroll fade blur pass1"),
                    layout: Some(&self.pass1_layout),
                    vertex_entry: Some("vs"),
                    vertex_buffers: &[],
                    primitive: rune_gpu::PrimitiveState::default(),
                    fragment_entry: Some("fs"),
                    fragment_constants: &[],
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            )
        };
        #[cfg(target_os = "windows")]
        if self.pass1_precompiled {
            let shaders = self.pass1_shader.as_ref().expect("pass1 shaders ensured");
            if let Some(pipeline) = crate::dxbc::checked(
                device,
                "scroll fade blur pass1",
                "compiling WGSL",
                || make(shaders),
            ) {
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    self.pass1_built_precompiled = true;
                }
                super::super::super::pipelines::cache::note_pipeline_compiled(device);
                self.pass1_entries.push((format, pipeline));
                return;
            }
            let wgsl = pass1_source();
            self.pass1_shader = Some(crate::dxbc::Shaders::from_effect_wgsl(
                device,
                Some("scroll fade blur pass1"),
                &wgsl,
            ));
            self.pass1_precompiled = false;
        }
        #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
        {
            self.pass1_built_precompiled = false;
        }
        let pipeline = make(self.pass1_shader.as_ref().expect("pass1 shaders ensured"));
        super::super::super::pipelines::cache::note_pipeline_compiled(device);
        self.pass1_entries.push((format, pipeline));
    }

    fn ensure_pass2_shaders(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.pass2_shader.is_some() {
            return;
        }
        let wgsl = composite_source();
        #[cfg(target_os = "windows")]
        let precompiled = if format != rune_gpu::TextureFormat::Rgba8Snorm
            && matches!(self.uber_key, crate::pipelines::cache::UberKey::Windfoil { precompiled: true })
        {
            crate::dxbc::scroll_fade_blur_composite(device, &wgsl)
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let (precompiled, _, _) = (None::<crate::dxbc::Shaders>, format, self.uber_key);
        #[cfg(target_os = "windows")]
        {
            self.pass2_precompiled = precompiled.is_some();
        }
        #[allow(
            clippy::unnecessary_literal_unwrap,
            reason = "off Windows there is no precompiled bytecode, so the option is a literal None"
        )]
        let shaders = precompiled.unwrap_or_else(|| {
            crate::dxbc::Shaders::from_effect_wgsl(device, Some("scroll fade blur composite"), &wgsl)
        });
        self.pass2_shader = Some(shaders);
    }

    pub fn ensure_pass2(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat, blend: BlendMode) {
        if self.pass2_entries.iter().any(|(f, b, _)| *f == format && *b == blend) {
            return;
        }
        self.ensure_pass2_shaders(device, format);
        let pipeline_cache = super::super::super::pipelines::cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("scroll fade blur composite"),
                    layout: Some(&self.pass2_layout),
                    vertex_entry: Some("vs"),
                    vertex_buffers: &[Some(super::super::super::metallib::uber_vertex_layout())],
                    primitive: super::super::super::metallib::uber_primitive(),
                    fragment_entry: Some("fs"),
                    fragment_constants: &[],
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: Some(super::super::super::blend_mode_state(blend)),
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            )
        };
        #[cfg(target_os = "windows")]
        if self.pass2_precompiled {
            let shaders = self.pass2_shader.as_ref().expect("pass2 shaders ensured");
            if let Some(pipeline) = crate::dxbc::checked(
                device,
                "scroll fade blur composite",
                "compiling WGSL",
                || make(shaders),
            ) {
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    self.pass2_built_precompiled = true;
                }
                super::super::super::pipelines::cache::note_pipeline_compiled(device);
                self.pass2_entries.push((format, blend, pipeline));
                return;
            }
            let wgsl = composite_source();
            self.pass2_shader = Some(crate::dxbc::Shaders::from_effect_wgsl(
                device,
                Some("scroll fade blur composite"),
                &wgsl,
            ));
            self.pass2_precompiled = false;
        }
        #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
        {
            self.pass2_built_precompiled = false;
        }
        let pipeline = make(self.pass2_shader.as_ref().expect("pass2 shaders ensured"));
        super::super::super::pipelines::cache::note_pipeline_compiled(device);
        self.pass2_entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        // At most `BlendMode::COUNT` distinct modes: dedup on the stack in first-seen order.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 1;
        for &(_, m, _) in &self.pass2_entries {
            if !modes[..len].contains(&m) {
                modes[len] = m;
                len += 1;
            }
        }
        for &mode in &modes[..len] {
            self.ensure_pass2(device, format, mode);
        }
    }

    #[inline]
    pub fn get_pass1(&self, format: rune_gpu::TextureFormat) -> Option<&rune_gpu::RenderPipeline> {
        self.pass1_entries.iter().find(|(f, _)| *f == format).map(|(_, p)| p)
    }

    #[inline]
    pub fn get_pass2(&self, format: rune_gpu::TextureFormat, blend: BlendMode) -> Option<&rune_gpu::RenderPipeline> {
        self.pass2_entries.iter().find(|(f, b, _)| *f == format && *b == blend).map(|(_, _, p)| p)
    }
}