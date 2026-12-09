//! Pre-compiled pipelines, bind-group layouts, shaders, and sampler for [`super::BackdropBlur`].
use super::*;

/// Scales destination RGBA by `1 - src.a` (`1 - cov` when sampling the 1x1 white mask).
const ERASE_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
};

/// Adds premultiplied `col * cov` onto a destination already scaled by `1 - cov`.
const ADD_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

fn composite_from_wgsl(device: &wgpu::Device, wgsl: &str) -> crate::render::dxbc::Shaders {
    crate::render::dxbc::Shaders::one(device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("backdrop blur composite"),
        source: wgpu::ShaderSource::Wgsl(wgsl.into()),
    }))
}

fn make_composite_shaders(device: &wgpu::Device) -> (crate::render::dxbc::Shaders, bool) {
    let wgsl = composite_wgsl();
    #[cfg(target_os = "windows")]
    let composite = crate::render::dxbc::backdrop_composite(device, &wgsl);
    #[cfg(not(target_os = "windows"))]
    let composite = None;
    let precompiled = composite.is_some();
    #[allow(clippy::unnecessary_literal_unwrap, reason = "off Windows there is no precompiled bytecode, so the option is a literal None")]
    let composite = composite.unwrap_or_else(|| composite_from_wgsl(device, &wgsl));
    (composite, precompiled)
}

/// Pre-compiled pipelines, layouts, shaders and sampler for [`super::BackdropBlur`], built
/// off-thread without allocating any GPU textures, buffers or bind groups until the first blurred
/// frame.
pub(in crate::render) struct WarmedBackdropBlur {
    uber_key: crate::render::pipelines::cache::UberKey,
    pub(super) format: wgpu::TextureFormat,
    pub(super) down: wgpu::RenderPipeline,
    pub(super) up: wgpu::RenderPipeline,
    pub(super) level_layout: wgpu::BindGroupLayout,
    pub(super) result_layout: wgpu::BindGroupLayout,
    composite_layout: wgpu::PipelineLayout,
    /// The composite's stages: precompiled (`composite_precompiled`) or from WGSL; cleared after
    /// warmup or when a window rests (`give_back` releases device-cached shader modules while
    /// keeping compiled `RenderPipeline`s warm) and recreated lazily only when an uncached
    /// pipeline misses `DevicePipelineCache`.
    composite: Option<crate::render::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    composite_precompiled: bool,
    pub(super) composites: Vec<(wgpu::TextureFormat, crate::render::pipelines::cache::BackdropCompositePipelines)>,
    pub(super) sampler: wgpu::Sampler,
}

impl WarmedBackdropBlur {
    pub(in crate::render) fn new(
        device: &wgpu::Device,
        uber: &wgpu::BindGroupLayout,
        uber_key: crate::render::pipelines::cache::UberKey,
        format: wgpu::TextureFormat,
    ) -> Self {
        use crate::render::pipelines::cache;
        let device_cache = cache::for_device(device);
        let precompiled_flag = cache::pass_precompiled();
        let base = device_cache
            .as_ref()
            .and_then(|c| c.get_backdrop_blur_base(format, precompiled_flag))
            .unwrap_or_else(|| {
                let texture = |binding| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                };
                let sampler_entry = |binding| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                };
                let levels_entry = |binding, visibility| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Level>() as u64),
                    },
                    count: None,
                };
                let level_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("backdrop blur level"),
                    entries: &[texture(0), texture(1), sampler_entry(2), levels_entry(3, wgpu::ShaderStages::FRAGMENT)],
                });
                let result_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("backdrop blur result"),
                    entries: &[texture(0), sampler_entry(1), levels_entry(2, wgpu::ShaderStages::FRAGMENT)],
                });
                let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("backdrop blur"),
                    bind_group_layouts: &[Some(&level_layout)],
                    immediate_size: 0,
                });
                let pass = |vertex: &wgpu::ShaderModule, fragment: &wgpu::ShaderModule, entry: &str| {
                    crate::render::pipelines::fullscreen::fullscreen_pipeline(
                        device,
                        crate::render::pipelines::fullscreen::FullscreenPipeline::new(
                            "backdrop blur", &layout, vertex, fragment, format,
                        ).fragment_entry(entry),
                    )
                };
                // DX12 takes the bytecode regen_dxbc compiled from this WGSL; elsewhere, or when it's stale or
                // refused, the WGSL compiles here.
                #[cfg(target_os = "windows")]
                let precompiled = crate::render::dxbc::backdrop_blur(device, BLUR_WGSL, |m| (pass(&m[0], &m[1], "fs_down"), pass(&m[0], &m[2], "fs_up")));
                #[cfg(not(target_os = "windows"))]
                let precompiled = None;
                #[allow(clippy::unnecessary_literal_unwrap, reason = "off Windows there is no precompiled bytecode, so the option is a literal None")]
                let (down, up) = precompiled.unwrap_or_else(|| {
                    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("backdrop blur"),
                        source: wgpu::ShaderSource::Wgsl(BLUR_WGSL.into()),
                    });
                    (pass(&shader, &shader, "fs_down"), pass(&shader, &shader, "fs_up"))
                });
                let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("backdrop blur"),
                    mag_filter: wgpu::FilterMode::Linear,
                    min_filter: wgpu::FilterMode::Linear,
                    ..Default::default()
                });
                let base = cache::BackdropBlurBase { down, up, level_layout, result_layout, sampler };
                if let Some(c) = &device_cache {
                    c.put_backdrop_blur_base(format, precompiled_flag, base.clone());
                }
                base
            });
        let comp_base = device_cache
            .as_ref()
            .and_then(|c| c.get_backdrop_composite_base(uber_key, precompiled_flag))
            .unwrap_or_else(|| {
                let (composite, composite_precompiled) = make_composite_shaders(device);
                let composite_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("backdrop blur composite"),
                    bind_group_layouts: &[Some(uber), Some(&base.result_layout)],
                    immediate_size: 0,
                });
                let comp_base = cache::BackdropCompositeBase {
                    composite_layout,
                    composite: Some(composite),
                    composite_precompiled,
                };
                if let Some(c) = &device_cache {
                    c.put_backdrop_composite_base(uber_key, precompiled_flag, comp_base.clone());
                }
                comp_base
            });
        Self {
            uber_key,
            format,
            down: base.down,
            up: base.up,
            level_layout: base.level_layout,
            result_layout: base.result_layout,
            composite_layout: comp_base.composite_layout,
            composite: comp_base.composite,
            #[cfg(target_os = "windows")]
            composite_precompiled: comp_base.composite_precompiled,
            composites: Vec::new(),
            sampler: base.sampler,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(in crate::render) fn drop_shader_module(&mut self) {
        self.composite = None;
    }

    fn ensure_composite_shaders(
        &mut self,
        device: &wgpu::Device,
        device_cache: Option<&crate::render::pipelines::cache::CacheHandle>,
        precompiled_flag: bool,
    ) {
        if self.composite.is_some() { return; }
        let cached_base = device_cache.and_then(|c| c.get_backdrop_composite_base(self.uber_key, precompiled_flag));
        if let Some(base) = &cached_base
            && let Some(shaders) = base.composite.clone()
        {
            self.composite = Some(shaders);
            #[cfg(target_os = "windows")]
            { self.composite_precompiled = base.composite_precompiled; }
            return;
        }
        #[cfg(target_os = "windows")]
        let (shaders, precompiled) = if self.composite_precompiled && cached_base.as_ref().is_none_or(|b| b.composite_precompiled) {
            make_composite_shaders(device)
        } else {
            (composite_from_wgsl(device, &composite_wgsl()), false)
        };
        #[cfg(not(target_os = "windows"))]
        let (shaders, precompiled) = (composite_from_wgsl(device, &composite_wgsl()), false);
        if let Some(c) = device_cache {
            c.put_backdrop_composite_base(
                self.uber_key,
                precompiled_flag,
                crate::render::pipelines::cache::BackdropCompositeBase {
                    composite_layout: self.composite_layout.clone(),
                    composite: Some(shaders.clone()),
                    composite_precompiled: precompiled,
                },
            );
        }
        self.composite = Some(shaders);
        #[cfg(target_os = "windows")]
        { self.composite_precompiled = precompiled; }
        #[cfg(not(target_os = "windows"))]
        let _ = precompiled;
    }

    pub(in crate::render) fn ensure_composite(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.composites.iter().any(|(f, _)| *f == format) { return; }
        let device_cache = crate::render::pipelines::cache::for_device(device);
        let precompiled_flag = crate::render::pipelines::cache::pass_precompiled();
        if let Some(cached) = device_cache
            .as_ref()
            .and_then(|c| c.get_backdrop_composite_pipeline(self.uber_key, format, precompiled_flag))
        {
            self.composites.push((format, cached));
            return;
        }
        self.ensure_composite_shaders(device, device_cache.as_ref(), precompiled_flag);
        let composite_layout = &self.composite_layout;
        let make_one = |shaders: &crate::render::dxbc::Shaders, label: &'static str, blend: wgpu::BlendState| {
            crate::render::pipelines::fullscreen::fullscreen_pipeline(
                device,
                crate::render::pipelines::fullscreen::FullscreenPipeline::new(
                    label, composite_layout, &shaders.vertex, &shaders.fragment, format,
                )
                .uber(&[Some(metallib::uber_vertex_layout())], metallib::uber_primitive())
                .blend(blend),
            )
        };
        let make = |shaders: &crate::render::dxbc::Shaders| crate::render::pipelines::cache::BackdropCompositePipelines {
            source_over: make_one(shaders, "backdrop blur composite", crate::render::blend_state(Blend::SourceOver)),
            erase: make_one(shaders, "backdrop blur composite erase", ERASE_BLEND),
            add: make_one(shaders, "backdrop blur composite add", ADD_BLEND),
        };
        #[cfg(target_os = "windows")]
        if self.composite_precompiled {
            let shaders = self.composite.as_ref().expect("composite shaders ensured");
            if let Some(pipelines) = crate::render::dxbc::checked(device, "backdrop blur composite", "compiling WGSL", || make(shaders)) {
                if let Some(c) = &device_cache {
                    c.put_backdrop_composite_pipeline(self.uber_key, format, precompiled_flag, pipelines.clone());
                }
                self.composites.push((format, pipelines));
                return;
            }
            let wgsl = composite_from_wgsl(device, &composite_wgsl());
            if let Some(c) = &device_cache {
                c.put_backdrop_composite_base(
                    self.uber_key,
                    precompiled_flag,
                    crate::render::pipelines::cache::BackdropCompositeBase {
                        composite_layout: self.composite_layout.clone(),
                        composite: Some(wgsl.clone()),
                        composite_precompiled: false,
                    },
                );
            }
            self.composite = Some(wgsl);
            self.composite_precompiled = false;
        }
        let pipelines = make(self.composite.as_ref().expect("composite shaders ensured"));
        if let Some(c) = &device_cache {
            c.put_backdrop_composite_pipeline(self.uber_key, format, precompiled_flag, pipelines.clone());
        }
        self.composites.push((format, pipelines));
    }
}
