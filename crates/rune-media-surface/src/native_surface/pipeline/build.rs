use super::{Blend, Building, SurfaceImporter, SurfaceRenderer, WGSL};
#[cfg(not(target_arch = "wasm32"))]
use super::{TIMING_SLOTS, TimingPool, completion};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

/// Clears a video's place by its coverage, colour and alpha alike: the window's pixels there go
/// transparent and the clip's own layer underneath shows (`video::windows::layer`).
#[cfg(target_os = "windows")]
const PUNCH: rune_gpu::BlendState = rune_gpu::BlendState { color: CLEAR, alpha: CLEAR };
#[cfg(target_os = "windows")]
const CLEAR: rune_gpu::BlendComponent = rune_gpu::BlendComponent { src_factor: rune_gpu::BlendFactor::Zero, dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha, operation: rune_gpu::BlendOperation::Add };

pub(in crate::native_surface) fn blend_state(blend: Blend) -> rune_gpu::BlendState {
    match blend {
        Blend::SourceOver => rune_gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        Blend::PlusLighter => {
            let add = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::One,
                dst_factor: rune_gpu::BlendFactor::One,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: add, alpha: add }
        }
    }
}

/// Returns secondary target formats in input order, excluding `primary` and duplicates.
pub(super) fn dedup_extra_formats(
    primary: rune_gpu::TextureFormat,
    extra: &[rune_gpu::TextureFormat],
) -> Vec<rune_gpu::TextureFormat> {
    let mut out = Vec::new();
    for &format in extra {
        if format != primary && !out.contains(&format) {
            out.push(format);
        }
    }
    out
}

fn texture_entry(binding: u32) -> rune_gpu::BindGroupLayoutEntry {
    rune_gpu::BindGroupLayoutEntry {
        binding,
        visibility: rune_gpu::ShaderStages::FRAGMENT,
        ty: rune_gpu::BindingType::Texture {
            sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
            view_dimension: rune_gpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

impl SurfaceRenderer {
    /// Creates a native surface renderer targeting `format`.
    ///
    /// Blending defaults to sRGB-encoded (`srgb_blend() == true`) for 8-bit non-sRGB targets
    /// (`Rgba8Unorm` and `Bgra8Unorm`), and to linear light (`srgb_blend() == false`) for
    /// `*Srgb` (`Rgba8UnormSrgb`, `Bgra8UnormSrgb`) and floating-point HDR (`Rgba16Float`)
    /// targets. Override with [`Self::set_srgb_blend`].
    ///
    /// ```no_run
    /// # fn demo(device: &rune_gpu::Device) {
    /// use rune_media_surface::native_surface::SurfaceRenderer;
    ///
    /// let srgb = SurfaceRenderer::new(device, rune_gpu::TextureFormat::Rgba8Unorm);
    /// assert!(srgb.srgb_blend());
    /// let linear = SurfaceRenderer::new(device, rune_gpu::TextureFormat::Rgba8UnormSrgb);
    /// assert!(!linear.srgb_blend());
    /// # }
    /// ```
    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        let layout = Self::bind_layout(device);
        let pipeline = Self::pipeline(device, &layout, format, Blend::SourceOver);
        Self::with_pipeline(device, format, layout, pipeline, Vec::new())
    }

    /// Starts compiling the renderer's primary and `extra` target-format pipelines on a thread
    /// of their own, and runs `done` once all of them are ready. Duplicate formats and entries
    /// matching `format` are skipped. The shader compiler takes hundreds of milliseconds (FXC on
    /// Windows), which on the UI thread froze a window's input and held the first picture back.
    #[doc(hidden)]
    pub fn build(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        extra: &[rune_gpu::TextureFormat],
        done: Box<dyn FnOnce() + Send>,
    ) -> Building {
        let extra_formats = dedup_extra_formats(format, extra);
        #[cfg(target_arch = "wasm32")]
        {
            let _ = device;
            done();
            Building { format, extra_formats }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let layout = Self::bind_layout(device);
            let (sender, built) = std::sync::mpsc::sync_channel(1);
            let (punch_sender, punch) = std::sync::mpsc::sync_channel(1);
            let (device_for, layout_for) = (device.clone(), layout.clone());
            let extra_for = extra_formats.clone();
            let spawned = std::thread::Builder::new().name("rune-video-pipeline".into()).spawn(move || {
                let primary = Self::pipeline(&device_for, &layout_for, format, Blend::SourceOver);
                let extra = extra_for
                    .into_iter()
                    .map(|f| (f, Self::pipeline(&device_for, &layout_for, f, Blend::SourceOver)))
                    .collect();
                sender.send((primary, extra)).ok();
                // A clip's layer (Windows) needs the punch; it compiles once the pictures can show.
                #[cfg(target_os = "windows")]
                {
                    done();
                    punch_sender.send(Self::pipeline_with(&device_for, &layout_for, format, PUNCH)).ok();
                }
                // Drop GPU handles before firing `done` so the detached worker cannot drop the
                // last `Device` reference concurrently with process teardown.
                #[cfg(not(target_os = "windows"))]
                {
                    drop((punch_sender, layout_for, device_for));
                    done();
                }
            });
            let ok = spawned.is_ok();
            Building {
                format,
                extra_formats,
                layout,
                built: ok.then_some(built),
                punch: std::sync::Mutex::new(ok.then_some(punch)),
            }
        }
    }

    /// The renderer `building` made, once its pipelines are ready; a build whose thread couldn't
    /// start or exited before sending compiles here.
    #[doc(hidden)]
    pub fn finish(device: &rune_gpu::Device, building: &Building) -> Option<Self> {
        Self::finish_inner(device, building, false)
    }

    /// Waits for `building`'s primary and extra pipelines to finish compiling on its worker
    /// thread, falling back to compiling on the caller if the worker could not start or exited
    /// before sending. Used by one-shot captures that have no follow-up frame.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn wait_finish(device: &rune_gpu::Device, building: &Building) -> Option<Self> {
        Self::finish_inner(device, building, true)
    }

    fn finish_inner(device: &rune_gpu::Device, building: &Building, wait: bool) -> Option<Self> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = wait;
            let mut renderer = Self::new(device, building.format);
            for &format in &building.extra_formats {
                renderer.ensure_format(device, format);
            }
            Some(renderer)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let build_sync = || {
                (
                    Self::pipeline(device, &building.layout, building.format, Blend::SourceOver),
                    building
                        .extra_formats
                        .iter()
                        .map(|&f| (f, Self::pipeline(device, &building.layout, f, Blend::SourceOver)))
                        .collect(),
                )
            };
            let (pipeline, extra, worker_live) = match &building.built {
                Some(built) => {
                    let recv = if wait {
                        built.recv().map_err(|_| std::sync::mpsc::TryRecvError::Disconnected)
                    } else {
                        built.try_recv()
                    };
                    match recv {
                        Ok((pipeline, extra)) => (pipeline, extra, true),
                        Err(std::sync::mpsc::TryRecvError::Empty) => return None,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            let (pipeline, extra) = build_sync();
                            (pipeline, extra, false)
                        }
                    }
                }
                None => {
                    let (pipeline, extra) = build_sync();
                    (pipeline, extra, false)
                }
            };
            let mut renderer = Self::with_pipeline(device, building.format, building.layout.clone(), pipeline, extra);
            if worker_live {
                // The punch arrives on this later, keyed to the primary format `build` compiled.
                renderer.punch_building = crate::native_surface::lock::lock(&building.punch)
                    .take()
                    .map(|rx| (building.format, rx));
            }
            Some(renderer)
        }
    }

    fn with_pipeline(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        layout: rune_gpu::BindGroupLayout,
        pipeline: rune_gpu::RenderPipeline,
        extra: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    ) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let timing_pool = device.features().contains(rune_gpu::Features::TIMESTAMP_QUERY).then(|| {
            Arc::new(TimingPool {
                queries: device.create_query_set(&rune_gpu::QuerySetDescriptor {
                    label: Some("video frame timestamps"),
                    ty: rune_gpu::QueryType::Timestamp,
                    count: TIMING_SLOTS * 2,
                }),
                free: std::sync::Mutex::new((0..TIMING_SLOTS).map(|i| i * 2).collect()),
                buffers: std::sync::Mutex::new(Vec::new()),
                #[cfg(test)]
                allocated_buffers: std::sync::atomic::AtomicUsize::new(0),
            })
        });
        #[cfg(not(target_arch = "wasm32"))]
        let resolves = Arc::new(completion::Parked::default());
        #[cfg(not(target_arch = "wasm32"))]
        let completion = completion::CompletionSlot::new(device.clone(), resolves.clone());
        let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            label: Some("video linear"),
            mag_filter: rune_gpu::FilterMode::Linear,
            min_filter: rune_gpu::FilterMode::Linear,
            ..Default::default()
        });
        let sampler_nearest = device.create_sampler(&rune_gpu::SamplerDescriptor {
            label: Some("video nearest"),
            address_mode_u: rune_gpu::AddressMode::ClampToEdge,
            address_mode_v: rune_gpu::AddressMode::ClampToEdge,
            address_mode_w: rune_gpu::AddressMode::ClampToEdge,
            mag_filter: rune_gpu::FilterMode::Nearest,
            min_filter: rune_gpu::FilterMode::Nearest,
            mipmap_filter: rune_gpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            timing_queue: std::sync::OnceLock::new(),
            #[cfg(not(target_arch = "wasm32"))]
            completion,
            #[cfg(not(target_arch = "wasm32"))]
            resolves,
            #[cfg(not(target_arch = "wasm32"))]
            device: device.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            timing_pool,
            #[cfg(not(target_arch = "wasm32"))]
            queries: None,
            #[cfg(not(target_arch = "wasm32"))]
            queries_used: std::sync::atomic::AtomicBool::new(false),
            pipeline,
            format,
            target_format: format,
            extra,
            additive: None,
            layout,
            sampler,
            sampler_nearest,
            importer: SurfaceImporter::new(device),
            draws: Vec::new(),
            collect_samples: std::sync::atomic::AtomicBool::new(false),
            sampled_surfaces: std::sync::Mutex::new(super::submit::SampledSurfaceLog::default()),
            punched: Vec::new(),
            punch: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            punch_building: None,
            srgb_blend: matches!(format, rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm),
            edr_headroom: 1.0,
            #[cfg(target_os = "android")]
            ycbcr_pipelines: std::sync::Mutex::new(crate::native_surface::android::YcbcrPipelineCache::default()),
            staging: None,
            #[cfg(test)]
            uniform_writes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub(super) fn bind_layout(device: &rune_gpu::Device) -> rune_gpu::BindGroupLayout {
        device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("video"),
            entries: &[
                rune_gpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: rune_gpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: rune_gpu::BindingType::Buffer {
                        ty: rune_gpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
                rune_gpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        })
    }

    pub(super) fn pipeline(device: &rune_gpu::Device, layout: &rune_gpu::BindGroupLayout, format: rune_gpu::TextureFormat, blend: Blend) -> rune_gpu::RenderPipeline {
        Self::pipeline_with(device, layout, format, blend_state(blend))
    }

    fn pipeline_with(device: &rune_gpu::Device, layout: &rune_gpu::BindGroupLayout, format: rune_gpu::TextureFormat, blend: rune_gpu::BlendState) -> rune_gpu::RenderPipeline {
        #[cfg(target_os = "windows")]
        if let Some(pipeline) = crate::native_surface::dxbc::pipeline(device, |vertex, fragment| Self::make_pipeline(device, layout, format, blend, vertex, fragment)) {
            return pipeline;
        }
        Self::wgsl_pipeline(device, layout, format, blend)
    }

    fn wgsl_pipeline(device: &rune_gpu::Device, layout: &rune_gpu::BindGroupLayout, format: rune_gpu::TextureFormat, blend: rune_gpu::BlendState) -> rune_gpu::RenderPipeline {
        crate::native_surface::register_builtin_libraries();
        let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("video"),
            source: rune_gpu::ShaderSource::Wgsl(WGSL.into()),
        });
        Self::make_pipeline(device, layout, format, blend, &shader, &shader)
    }

    /// The pipeline from WGSL whatever the precompiled bytecode is, for `regen_dxbc` and its
    /// freshness test, which take the HLSL wgpu logs while it compiles.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn compile_wgsl_now(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        let layout = Self::bind_layout(device);
        drop(Self::wgsl_pipeline(device, &layout, format, blend_state(Blend::SourceOver)));
    }

    fn make_pipeline(
        device: &rune_gpu::Device,
        layout: &rune_gpu::BindGroupLayout,
        format: rune_gpu::TextureFormat,
        blend: rune_gpu::BlendState,
        vertex: &rune_gpu::ShaderModule,
        fragment: &rune_gpu::ShaderModule,
    ) -> rune_gpu::RenderPipeline {
        let pl = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("video"),
            bind_group_layouts: &[Some(layout)],
            immediate_size: 0,
        });
        device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
            label: Some("video"),
            layout: Some(&pl),
            vertex: rune_gpu::VertexState {
                module: vertex,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: rune_gpu::PrimitiveState { topology: rune_gpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module: fragment,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(rune_gpu::ColorTargetState {
                    format,
                    blend: Some(blend),
                    write_mask: rune_gpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    #[doc(hidden)]
    pub fn has_format(&self, format: rune_gpu::TextureFormat) -> bool {
        format == self.format || self.extra.iter().any(|(f, _)| *f == format)
    }

    #[doc(hidden)]
    pub fn ensure_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if !self.has_format(format) {
            self.extra.push((format, Self::pipeline(device, &self.layout, format, Blend::SourceOver)));
        }
    }

    #[doc(hidden)]
    pub fn add_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> bool {
        if self.has_format(format) {
            return false;
        }
        self.ensure_format(device, format);
        true
    }

    #[doc(hidden)]
    pub fn add_plus_lighter(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.additive.as_ref().is_none_or(|(f, _)| *f != format) {
            self.additive = Some((format, Self::pipeline(device, &self.layout, format, Blend::PlusLighter)));
        }
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    /// Punches these surfaces' places out of the window's pixels from the next `prepare` on,
    /// once the punch pipeline has compiled (`punch_ready`).
    pub fn set_punched(&mut self, keys: Vec<usize>) {
        self.punched = keys;
    }

    #[inline]
    pub(super) fn punch_for(
        &self,
        format: rune_gpu::TextureFormat,
    ) -> Option<&rune_gpu::RenderPipeline> {
        self.punch.iter().find(|(f, _)| *f == format).map(|(_, p)| p)
    }

    /// Whether the punch pipeline for the active `target_format` has compiled. Compiles it on a
    /// worker thread when missing (including after SDR <-> HDR switches), keeping prior formats
    /// cached so switching back is immediate.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn punch_ready(&mut self) -> bool {
        let format = self.target_format;
        match self.punch_building.as_ref().map(|(f, rx)| (*f, rx.try_recv())) {
            Some((building_fmt, Ok(p))) => {
                if self.punch_for(building_fmt).is_none() {
                    self.punch.push((building_fmt, p));
                }
                self.punch_building = None;
            }
            Some((_, Err(std::sync::mpsc::TryRecvError::Disconnected))) => {
                self.punch_building = None;
            }
            Some((_, Err(std::sync::mpsc::TryRecvError::Empty))) | None => {}
        }
        if self.punch_for(format).is_some() {
            return true;
        }
        if self.punch_building.as_ref().is_none_or(|(f, _)| *f != format) {
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            let (device, layout) = (self.device.clone(), self.layout.clone());
            let spawned = std::thread::Builder::new()
                .name("rune-video-punch".into())
                .spawn(move || drop(sender.send(Self::pipeline_with(&device, &layout, format, PUNCH))));
            if spawned.is_err() {
                return false;
            }
            self.punch_building = Some((format, receiver));
        }
        if let Some(p) = self.punch_building.as_ref().and_then(|(_, b)| b.try_recv().ok()) {
            self.punch.push((format, p));
            self.punch_building = None;
        }
        self.punch_for(format).is_some()
    }
}
