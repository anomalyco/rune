use super::{Blend, Building, SurfaceImporter, SurfaceRenderer, WGSL};
#[cfg(any(target_os = "windows", target_os = "macos"))]
use super::PunchState;
#[cfg(not(target_arch = "wasm32"))]
use super::{TIMING_SLOTS, TimingPool, completion};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

/// Clears a video's place by its coverage, colour and alpha alike: the window's pixels there go
/// transparent and the clip's own layer underneath shows (`video::windows::layer`).
#[cfg(any(target_os = "windows", target_os = "macos"))]
const PUNCH: wgpu::BlendState = wgpu::BlendState { color: CLEAR, alpha: CLEAR };
#[cfg(any(target_os = "windows", target_os = "macos"))]
const CLEAR: wgpu::BlendComponent = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add };

fn blend_state(blend: Blend) -> wgpu::BlendState {
    match blend {
        Blend::SourceOver => wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        Blend::PlusLighter => {
            let add = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            };
            wgpu::BlendState { color: add, alpha: add }
        }
    }
}

/// Returns secondary target formats in input order, excluding `primary` and duplicates.
pub(super) fn dedup_extra_formats(
    primary: wgpu::TextureFormat,
    extra: &[wgpu::TextureFormat],
) -> Vec<wgpu::TextureFormat> {
    let mut out = Vec::new();
    for &format in extra {
        if format != primary && !out.contains(&format) {
            out.push(format);
        }
    }
    out
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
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

impl SurfaceRenderer {
    /// Creates a native surface renderer targeting `format`.
    ///
    /// Blending defaults to sRGB-encoded (`srgb_blend() == true`) for 8-bit non-sRGB targets
    /// (`Rgba8Unorm` and `Bgra8Unorm`), and to linear light (`srgb_blend() == false`) for
    /// `*Srgb` (`Rgba8UnormSrgb`, `Bgra8UnormSrgb`) and floating-point HDR (`Rgba16Float`)
    /// targets. Override with [`Self::set_srgb_blend`].
    ///
    /// ```no_run
    /// # fn demo(device: &wgpu::Device) {
    /// use rune_media::native_surface::SurfaceRenderer;
    ///
    /// let srgb = SurfaceRenderer::new(device, wgpu::TextureFormat::Rgba8Unorm);
    /// assert!(srgb.srgb_blend());
    /// let linear = SurfaceRenderer::new(device, wgpu::TextureFormat::Rgba8UnormSrgb);
    /// assert!(!linear.srgb_blend());
    /// # }
    /// ```
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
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
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        extra: &[wgpu::TextureFormat],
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
                done();
                // A clip's layer (Windows) needs the punch; it compiles once the pictures can show.
                #[cfg(target_os = "windows")]
                punch_sender.send(Self::pipeline_with(&device_for, &layout_for, format, PUNCH)).ok();
                #[cfg(not(target_os = "windows"))]
                drop(punch_sender);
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
    pub fn finish(device: &wgpu::Device, building: &Building) -> Option<Self> {
        #[cfg(target_arch = "wasm32")]
        {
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
                Some(built) => match built.try_recv() {
                    Ok((pipeline, extra)) => (pipeline, extra, true),
                    Err(std::sync::mpsc::TryRecvError::Empty) => return None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let (pipeline, extra) = build_sync();
                        (pipeline, extra, false)
                    }
                },
                None => {
                    let (pipeline, extra) = build_sync();
                    (pipeline, extra, false)
                }
            };
            let mut renderer = Self::with_pipeline(device, building.format, building.layout.clone(), pipeline, extra);
            if worker_live && cfg!(target_os = "windows") {
                // The punch arrives on this later.
                renderer.punch_building = crate::lock::lock(&building.punch).take().map(|rx| (building.format, rx));
            }
            Some(renderer)
        }
    }

    fn with_pipeline(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        layout: wgpu::BindGroupLayout,
        pipeline: wgpu::RenderPipeline,
        extra: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    ) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let timing_pool = device.features().contains(wgpu::Features::TIMESTAMP_QUERY).then(|| {
            Arc::new(TimingPool {
                queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("video frame timestamps"),
                    ty: wgpu::QueryType::Timestamp,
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
        let completion = completion::CompletionWorker::spawn(device.clone(), resolves.clone());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let sampler_nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video nearest"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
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
            extra,
            additive: None,
            layout,
            sampler,
            sampler_nearest,
            importer: SurfaceImporter::new(device),
            draws: Vec::new(),
            punched: Vec::new(),
            punch_format: format,
            punch: Vec::new(),
            stand_in: None,
            #[cfg(not(target_arch = "wasm32"))]
            punch_building: None,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            punch_failed: Vec::new(),
            srgb_blend: matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm),
            edr_headroom: 1.0,
            staging: None,
            #[cfg(test)]
            uniform_writes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub(super) fn bind_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                texture_entry(1),
                texture_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        })
    }

    fn pipeline(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, format: wgpu::TextureFormat, blend: Blend) -> wgpu::RenderPipeline {
        Self::pipeline_with(device, layout, format, blend_state(blend))
    }

    fn pipeline_with(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, format: wgpu::TextureFormat, blend: wgpu::BlendState) -> wgpu::RenderPipeline {
        #[cfg(target_os = "windows")]
        if let Some(pipeline) = crate::native_surface::dxbc::pipeline(device, |vertex, fragment| Self::make_pipeline(device, layout, format, blend, vertex, fragment)) {
            return pipeline;
        }
        Self::wgsl_pipeline(device, layout, format, blend)
    }

    fn wgsl_pipeline(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, format: wgpu::TextureFormat, blend: wgpu::BlendState) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("video"),
            source: wgpu::ShaderSource::Wgsl(WGSL.into()),
        });
        Self::make_pipeline(device, layout, format, blend, &shader, &shader)
    }

    /// The pipeline from WGSL whatever the precompiled bytecode is, for `regen_dxbc` and its
    /// freshness test, which take the HLSL wgpu logs while it compiles.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn compile_wgsl_now(device: &wgpu::Device, format: wgpu::TextureFormat) {
        let layout = Self::bind_layout(device);
        drop(Self::wgsl_pipeline(device, &layout, format, blend_state(Blend::SourceOver)));
    }

    fn make_pipeline(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
        blend: wgpu::BlendState,
        vertex: &wgpu::ShaderModule,
        fragment: &wgpu::ShaderModule,
    ) -> wgpu::RenderPipeline {
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video"),
            bind_group_layouts: &[Some(layout)],
            immediate_size: 0,
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: vertex,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: fragment,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    #[doc(hidden)]
    pub fn has_format(&self, format: wgpu::TextureFormat) -> bool {
        format == self.format || self.extra.iter().any(|(f, _)| *f == format)
    }

    #[doc(hidden)]
    pub fn ensure_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if !self.has_format(format) {
            self.extra.push((format, Self::pipeline(device, &self.layout, format, Blend::SourceOver)));
        }
    }

    #[doc(hidden)]
    pub fn add_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> bool {
        if self.has_format(format) {
            return false;
        }
        self.ensure_format(device, format);
        true
    }

    #[doc(hidden)]
    pub fn add_plus_lighter(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.additive.as_ref().is_none_or(|(f, _)| *f != format) {
            self.additive = Some((format, Self::pipeline(device, &self.layout, format, Blend::PlusLighter)));
        }
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[doc(hidden)]
    /// Punches these surfaces' places out of the window's pixels from the next `prepare` on,
    /// once the punch pipeline has compiled (`punch_ready`).
    pub fn set_punched(&mut self, keys: Vec<usize>) {
        self.punched = keys;
    }

    /// Updates the main-pass target format used by [`Self::punch_state`] and `prepare`.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[doc(hidden)]
    pub fn set_punch_format(&mut self, format: wgpu::TextureFormat) {
        self.punch_format = format;
    }

    /// Compilation state of the punch pipeline for the active target format. Starts compiling on
    /// a background thread on first query and latches [`PunchState::Failed`] if spawning fails or
    /// the worker disconnects before sending, so callers never spin at 60 Hz.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[doc(hidden)]
    pub fn punch_state(&mut self) -> PunchState {
        let format = self.punch_format;
        if self.punch.iter().any(|(f, _)| *f == format) {
            return PunchState::Ready;
        }
        if self.punch_failed.contains(&format) {
            return PunchState::Failed;
        }
        if let Some((building_fmt, rx)) = &self.punch_building {
            let building_fmt = *building_fmt;
            match rx.try_recv() {
                Ok(p) => {
                    self.punch_building = None;
                    if !self.punch.iter().any(|(f, _)| *f == building_fmt) {
                        self.punch.push((building_fmt, p));
                    }
                    if building_fmt == format {
                        return PunchState::Ready;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if building_fmt == format {
                        return PunchState::Building;
                    }
                    self.punch_building = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.punch_building = None;
                    if !self.punch_failed.contains(&building_fmt) {
                        self.punch_failed.push(building_fmt);
                    }
                    if building_fmt == format {
                        return PunchState::Failed;
                    }
                }
            }
        }
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let (device, layout) = (self.device.clone(), self.layout.clone());
        let spawned = std::thread::Builder::new()
            .name("rune-video-punch".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                let pipeline = objc2::rc::autoreleasepool(|_| {
                    Self::pipeline_with(&device, &layout, format, PUNCH)
                });
                #[cfg(not(target_os = "macos"))]
                let pipeline = Self::pipeline_with(&device, &layout, format, PUNCH);
                drop(sender.send(pipeline));
            });
        if spawned.is_err() {
            self.punch_failed.push(format);
            return PunchState::Failed;
        }
        self.punch_building = Some((format, receiver));
        PunchState::Building
    }

    /// The punch pipeline has compiled for the active target format.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[doc(hidden)]
    pub fn punch_ready(&mut self) -> bool {
        self.punch_state() == PunchState::Ready
    }
}
