//! Pre-compiled pipelines, bind-group layouts, shaders, and sampler for [`super::BackdropBlur`].
use super::*;

/// Scales destination RGBA by `1 - src.a` (`1 - cov` when sampling the 1x1 white mask).
const ERASE_BLEND: rune_gpu::BlendState = rune_gpu::BlendState {
    color: rune_gpu::BlendComponent {
        src_factor: rune_gpu::BlendFactor::Zero,
        dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
        operation: rune_gpu::BlendOperation::Add,
    },
    alpha: rune_gpu::BlendComponent {
        src_factor: rune_gpu::BlendFactor::Zero,
        dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
        operation: rune_gpu::BlendOperation::Add,
    },
};

/// Adds premultiplied `col * cov` onto a destination already scaled by `1 - cov`.
pub(super) const ADD_BLEND: rune_gpu::BlendState = rune_gpu::BlendState {
    color: rune_gpu::BlendComponent {
        src_factor: rune_gpu::BlendFactor::One,
        dst_factor: rune_gpu::BlendFactor::One,
        operation: rune_gpu::BlendOperation::Add,
    },
    alpha: rune_gpu::BlendComponent {
        src_factor: rune_gpu::BlendFactor::One,
        dst_factor: rune_gpu::BlendFactor::One,
        operation: rune_gpu::BlendOperation::Add,
    },
};

fn composite_from_wgsl(device: &rune_gpu::Device, wgsl: &str) -> crate::dxbc::Shaders {
    crate::dxbc::Shaders::from_wgsl(device, Some("backdrop blur composite"), wgsl)
}

fn make_composite_shaders(device: &rune_gpu::Device) -> (crate::dxbc::Shaders, bool) {
    let wgsl = composite_wgsl();
    #[cfg(target_os = "windows")]
    let composite = crate::dxbc::backdrop_composite(device, &wgsl);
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
pub struct WarmedBackdropBlur {
    pub(super) uber_key: crate::pipelines::cache::UberKey,
    pub format: rune_gpu::TextureFormat,
    pub down: rune_gpu::RenderPipeline,
    pub up: rune_gpu::RenderPipeline,
    pub level_layout: rune_gpu::BindGroupLayout,
    pub result_layout: rune_gpu::BindGroupLayout,
    composite_layout: rune_gpu::PipelineLayout,
    /// The composite's stages: precompiled (`composite_precompiled`) or from WGSL; cleared after
    /// warmup or when a window rests (`give_back` releases device-cached shader modules while
    /// keeping compiled `RenderPipeline`s warm) and recreated lazily only when an uncached
    /// pipeline misses `DevicePipelineCache`.
    composite: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    composite_precompiled: bool,
    pub composites: Vec<(rune_gpu::TextureFormat, crate::pipelines::cache::BackdropCompositePipelines)>,
    pub sampler: rune_gpu::Sampler,
}

impl WarmedBackdropBlur {
    pub fn new(
        device: &rune_gpu::Device,
        uber: &rune_gpu::BindGroupLayout,
        uber_key: crate::pipelines::cache::UberKey,
        format: rune_gpu::TextureFormat,
    ) -> Self {
        super::hooks::register_backdrop_blur();
        use crate::pipelines::cache;
        let device_cache = cache::for_device(device);
        let precompiled_flag = cache::pass_precompiled();
        let base = device_cache
            .as_ref()
            .and_then(|c| c.get_backdrop_blur_base(format, precompiled_flag))
            .unwrap_or_else(|| {
                let texture = |binding| rune_gpu::BindGroupLayoutEntry {
                    binding,
                    visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::Texture {
                        sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                        view_dimension: rune_gpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                };
                let sampler_entry = |binding| rune_gpu::BindGroupLayoutEntry {
                    binding,
                    visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                    count: None,
                };
                let levels_entry = |binding, visibility| rune_gpu::BindGroupLayoutEntry {
                    binding,
                    visibility,
                    ty: rune_gpu::BindingType::Buffer {
                        ty: rune_gpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: rune_gpu::BufferSize::new(std::mem::size_of::<Level>() as u64),
                    },
                    count: None,
                };
                let level_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                    label: Some("backdrop blur level"),
                    entries: &[texture(0), texture(1), sampler_entry(2), levels_entry(3, rune_gpu::ShaderStages::FRAGMENT)],
                });
                let result_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                    label: Some("backdrop blur result"),
                    entries: &[texture(0), sampler_entry(1), levels_entry(2, rune_gpu::ShaderStages::FRAGMENT)],
                });
                let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                    label: Some("backdrop blur"),
                    bind_group_layouts: &[Some(&level_layout)],
                    immediate_size: 0,
                });
                let pass = |vertex: &rune_gpu::ShaderModule, fragment: &rune_gpu::ShaderModule, entry: &str| {
                    crate::pipelines::fullscreen::fullscreen_pipeline(
                        device,
                        crate::pipelines::fullscreen::FullscreenPipeline::new(
                            "backdrop blur", &layout, vertex, fragment, format,
                        ).fragment_entry(entry),
                    )
                };
                // DX12 takes the bytecode regen_dxbc compiled from this WGSL; elsewhere, or when it's stale or
                // refused, the WGSL compiles here.
                #[cfg(target_os = "windows")]
                let precompiled = crate::dxbc::backdrop_blur(device, BLUR_WGSL, |m| (pass(&m[0], &m[1], "fs_down"), pass(&m[0], &m[2], "fs_up")));
                #[cfg(not(target_os = "windows"))]
                let precompiled = None;
                #[allow(clippy::unnecessary_literal_unwrap, reason = "off Windows there is no precompiled bytecode, so the option is a literal None")]
                let (down, up) = precompiled.unwrap_or_else(|| {
                    crate::dxbc::release_vulkan_ir_after(|| {
                        let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
                            label: Some("backdrop blur"),
                            source: rune_gpu::ShaderSource::Wgsl(BLUR_WGSL.into()),
                        });
                        (pass(&shader, &shader, "fs_down"), pass(&shader, &shader, "fs_up"))
                    })
                });
                let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
                    label: Some("backdrop blur"),
                    mag_filter: rune_gpu::FilterMode::Linear,
                    min_filter: rune_gpu::FilterMode::Linear,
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
                let composite_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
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

    pub fn drop_shader_module(&mut self) {
        self.composite = None;
    }

    fn ensure_composite_shaders(
        &mut self,
        device: &rune_gpu::Device,
        device_cache: Option<&crate::pipelines::cache::CacheHandle>,
        precompiled_flag: bool,
    ) {
        if self.composite.is_some() { return; }
        let mut cached_base = device_cache.and_then(|c| c.get_backdrop_composite_base(self.uber_key, precompiled_flag));
        // `cached_base` is an owned copy: move its shaders out instead of cloning both modules.
        if let Some(base) = &mut cached_base
            && let Some(shaders) = base.composite.take()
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
                crate::pipelines::cache::BackdropCompositeBase {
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

    pub fn ensure_composite(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.composites.iter().any(|(f, _)| *f == format) { return; }
        let device_cache = crate::pipelines::cache::for_device(device);
        let precompiled_flag = crate::pipelines::cache::pass_precompiled();
        if let Some(cached) = device_cache
            .as_ref()
            .and_then(|c| c.get_backdrop_composite_pipeline(self.uber_key, format, precompiled_flag))
        {
            self.composites.push((format, cached));
            return;
        }
        self.ensure_composite_shaders(device, device_cache.as_ref(), precompiled_flag);
        let composite_layout = &self.composite_layout;
        let make_one = |shaders: &crate::dxbc::Shaders, label: &'static str, blend: rune_gpu::BlendState| {
            crate::pipelines::fullscreen::fullscreen_pipeline(
                device,
                crate::pipelines::fullscreen::FullscreenPipeline::shaders(
                    label, composite_layout, shaders, format,
                )
                .uber(&[Some(metallib::uber_vertex_layout())], metallib::uber_primitive())
                .blend(blend),
            )
        };
        let make = |shaders: &crate::dxbc::Shaders| crate::pipelines::cache::BackdropCompositePipelines {
            source_over: make_one(shaders, "backdrop blur composite", crate::blend_state(Blend::SourceOver)),
            erase: make_one(shaders, "backdrop blur composite erase", ERASE_BLEND),
            add: make_one(shaders, "backdrop blur composite add", ADD_BLEND),
        };
        #[cfg(target_os = "windows")]
        if self.composite_precompiled {
            let shaders = self.composite.as_ref().expect("composite shaders ensured");
            if let Some(pipelines) = crate::dxbc::checked(device, "backdrop blur composite", "compiling WGSL", || make(shaders)) {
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
                    crate::pipelines::cache::BackdropCompositeBase {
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
