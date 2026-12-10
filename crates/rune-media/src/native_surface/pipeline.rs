#[cfg(not(target_arch = "wasm32"))]
pub(super) mod completion;
mod external_texture;
#[cfg(test)]
mod external_texture_tests;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
mod frame;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod frame_tests;
mod imported;
mod importer;

pub use external_texture::{
    ExternalSurface, ExternalTextureColorSpace, ExternalTextureOptions, external_texture_descriptor,
};
#[cfg(any(target_os = "windows", target_os = "linux", test))]
pub(super) use imported::copy_slot_bytes;
pub use importer::{ImportResidency, ImportedSurface, SurfaceImporter};

use super::*;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
use importer::Imported;
use rune_core::Blend;

/// The video pass's shader; on Windows its DX12 bytecode ships precompiled (`dxbc.rs`).
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
pub(super) const WGSL: &str = include_str!("video.wgsl");

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
#[doc(hidden)]
pub struct Building(std::convert::Infallible);

/// Standalone pipeline, also used by Rune's renderer. Uninhabited on `wasm32` when the
/// `web-video` feature is disabled, so `Option<SurfaceRenderer>` is zero-sized and `video.wgsl`
/// is omitted from size-constrained web builds.
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
pub struct SurfaceRenderer(std::convert::Infallible);

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-video")))]
impl SurfaceRenderer {
    pub fn new(_: &wgpu::Device, _: wgpu::TextureFormat) -> Self {
        panic!("native surfaces are unsupported on web")
    }
    #[doc(hidden)]
    pub fn build(_: &wgpu::Device, _: wgpu::TextureFormat, _: Box<dyn FnOnce() + Send>) -> Building {
        panic!("native surfaces are unsupported on web")
    }
    #[doc(hidden)]
    pub fn finish(_: &wgpu::Device, _: &Building) -> Option<Self> {
        None
    }
    pub fn set_srgb_blend(&mut self, _: bool) { match self.0 {} }
    pub fn srgb_blend(&self) -> bool { match self.0 {} }
    pub fn set_edr_headroom(&mut self, _: f32) { match self.0 {} }
    pub fn edr_headroom(&self) -> f32 { match self.0 {} }
    #[doc(hidden)]
    pub fn set_staging(&mut self, _: rune_staging::Staging) { match self.0 {} }
    #[doc(hidden)]
    pub fn add_format(&mut self, _: &wgpu::Device, _: wgpu::TextureFormat) { match self.0 {} }
    #[doc(hidden)]
    pub fn add_plus_lighter(&mut self, _: &wgpu::Device, _: wgpu::TextureFormat) { match self.0 {} }
    pub fn surface_texture(&mut self, _: &wgpu::Queue, _: &NativeSurface) -> Result<Option<ImportedSurface>, String> { match self.0 {} }
    #[doc(hidden)]
    pub fn adopt_importer(&mut self, _: SurfaceImporter) { match self.0 {} }
    #[doc(hidden)]
    pub fn note_frame_submitted(&self) { match self.0 {} }
    /// Logical GPU residency snapshot for imported native-surface textures.
    pub fn residency(&self) -> ImportResidency { match self.0 {} }
    pub fn prepare(&mut self, _: &wgpu::Device, _: &wgpu::Queue, _: &[SurfaceDraw], _: (u32, u32)) { match self.0 {} }
    pub fn len(&self) -> usize { match self.0 {} }
    pub fn is_empty(&self) -> bool { match self.0 {} }
    #[doc(hidden)]
    pub fn draws_nothing(&self) -> bool { match self.0 {} }
    pub fn timestamp_writes(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> { match self.0 {} }
    #[doc(hidden)]
    pub fn draw_main(&self, _: &mut wgpu::RenderPass<'_>, _: usize, _: wgpu::TextureFormat, _: Blend) { match self.0 {} }
    #[doc(hidden)]
    pub fn draw_isolated(&self, _: &mut wgpu::RenderPass<'_>, _: usize, _: wgpu::TextureFormat, _: Blend) { match self.0 {} }
    pub fn before_instance(&self, _: usize) -> u32 { match self.0 {} }
    #[doc(hidden)]
    pub fn target(&self, _: &wgpu::Queue, _: usize, _: [f32; 4]) { match self.0 {} }
    pub fn draw(&self, _: &mut wgpu::RenderPass<'_>, _: usize) { match self.0 {} }
    #[doc(hidden)]
    pub fn draw_format(&self, _: &mut wgpu::RenderPass<'_>, _: usize, _: wgpu::TextureFormat) { match self.0 {} }
    #[doc(hidden)]
    pub fn draw_blended(&self, _: &mut wgpu::RenderPass<'_>, _: usize, _: wgpu::TextureFormat, _: Blend) { match self.0 {} }
    pub fn encode_waits(&self, _: &mut wgpu::CommandEncoder) { match self.0 {} }
    pub fn submit(&self, _: &wgpu::Queue, _: wgpu::CommandEncoder) -> wgpu::SubmissionIndex { match self.0 {} }
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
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

/// A renderer whose pipeline compiles on a thread of its own (`SurfaceRenderer::build`),
/// or synchronously on `wasm32` where OS threads are unavailable.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
#[doc(hidden)]
pub struct Building {
    format: wgpu::TextureFormat,
    #[cfg(not(target_arch = "wasm32"))]
    layout: wgpu::BindGroupLayout,
    /// The compiled pipeline, once sent; None when the thread couldn't start.
    #[cfg(not(target_arch = "wasm32"))]
    built: Option<std::sync::mpsc::Receiver<wgpu::RenderPipeline>>,
    /// The punch pipeline (`SurfaceRenderer::set_punched`), compiled next on the same thread;
    /// the renderer takes the receiver.
    #[cfg(not(target_arch = "wasm32"))]
    punch: std::sync::Mutex<Option<std::sync::mpsc::Receiver<wgpu::RenderPipeline>>>,
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
struct Prepared {
    drawn: std::sync::atomic::AtomicBool,
    #[cfg(target_os = "macos")]
    wait_encoded: std::sync::atomic::AtomicBool,
    before: u32,
    bind: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    /// Last uniform bytes uploaded to `uniform` and the `Staging::lost()` generation at upload
    /// time, so identical frames skip redundant GPU writes while staying coherent with
    /// `SurfaceRenderer::target` viewport updates and dropped staging encoders.
    uniform_cache: std::sync::Mutex<frame::UniformCache>,
    imported: Arc<Imported>,
    surface: NativeSurface,
    /// Sampling filter currently bound in `bind`.
    filter: ImageFilter,
    /// Bind groups this draw made for other textures/filters, newest last: a decoder cycles a
    /// few, so a new picture in one it drew before binds with no allocation.
    binds: std::collections::VecDeque<([wgpu::Texture; 2], ImageFilter, wgpu::BindGroup)>,
    /// Its place is punched out of the window's pixels, for the clip's own layer underneath.
    punch: bool,
    /// It was drawn inside an isolated layer, where a punch can't reach the window.
    isolated: std::sync::atomic::AtomicBool,
}

/// Clears a video's place by its coverage, colour and alpha alike: the window's pixels there go
/// transparent and the clip's own layer underneath shows (`video::windows::layer`).
#[cfg(target_os = "windows")]
const PUNCH: wgpu::BlendState = wgpu::BlendState { color: CLEAR, alpha: CLEAR };
#[cfg(target_os = "windows")]
const CLEAR: wgpu::BlendComponent = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add };

// Metal has a small limit on live counter sample buffers. Keep one query set and lease
// disjoint pairs until their deferred resolve/readback completes, rather than allocating
// a query set for every queued frame. Timing may be omitted; rendering never waits.
#[cfg(not(target_arch = "wasm32"))]
const TIMING_SLOTS: u32 = 8;
#[cfg(not(target_arch = "wasm32"))]
pub(super) const TIMESTAMP_BYTES: u64 = 16;

/// Reusable GPU buffers for one deferred timestamp resolve + readback pair.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct TimingBuffers {
    pub(super) resolve: wgpu::Buffer,
    pub(super) readback: wgpu::Buffer,
}

#[cfg(not(target_arch = "wasm32"))]
struct TimingPool {
    queries: wgpu::QuerySet,
    free: std::sync::Mutex<Vec<u32>>,
    /// Pooled `(resolve, readback)` pairs, lazily allocated and capped at `TIMING_SLOTS`.
    buffers: std::sync::Mutex<Vec<TimingBuffers>>,
    #[cfg(test)]
    allocated_buffers: std::sync::atomic::AtomicUsize,
}
#[cfg(not(target_arch = "wasm32"))]
impl TimingPool {
    fn take(self: &Arc<Self>) -> Option<Arc<TimingSlot>> {
        self.free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .map(|start| Arc::new(TimingSlot { pool: self.clone(), start }))
    }

    /// Acquires a pooled `(resolve, readback)` buffer pair of at least `size` bytes, creating
    /// fresh buffers only when none in the pool fits.
    fn acquire_buffers(&self, device: &wgpu::Device, size: u64) -> TimingBuffers {
        let pooled = {
            let mut free = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
            free.iter()
                .rposition(|b| b.resolve.size() >= size && b.readback.size() >= size)
                .map(|i| free.swap_remove(i))
        };
        if let Some(buffers) = pooled {
            return buffers;
        }
        #[cfg(test)]
        self.allocated_buffers.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let resolve = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video timestamps"),
            size,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video timestamp readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        TimingBuffers { resolve, readback }
    }

    /// Returns an unmapped, GPU-idle buffer pair to the pool, dropping overflow outside the lock.
    fn recycle_buffers(&self, buffers: TimingBuffers) {
        let overflow = {
            let mut free = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
            if free.len() < TIMING_SLOTS as usize {
                free.push(buffers);
                None
            } else {
                Some(buffers)
            }
        };
        drop(overflow);
    }
}
#[cfg(not(target_arch = "wasm32"))]
struct TimingSlot {
    pool: Arc<TimingPool>,
    start: u32,
}
#[cfg(not(target_arch = "wasm32"))]
impl Drop for TimingSlot {
    fn drop(&mut self) {
        self.pool.free.lock().unwrap_or_else(|e| e.into_inner()).push(self.start);
    }
}

/// Standalone pipeline, also used by Rune's renderer. A frame must be submitted through `submit`
/// for timing notifications; texture lifetimes are safe even with ordinary wgpu submission.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
pub struct SurfaceRenderer {
    /// The queue timestamp resolves go to, held here so their callbacks hold it weakly.
    #[cfg(not(target_arch = "wasm32"))]
    timing_queue: std::sync::OnceLock<Arc<wgpu::Queue>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) completion: completion::CompletionWorker,
    /// Timestamp resolves a completion callback couldn't submit yet (`completion::Parked`).
    #[cfg(not(target_arch = "wasm32"))]
    resolves: Arc<completion::Parked<completion::Resolve>>,
    #[cfg(not(target_arch = "wasm32"))]
    device: wgpu::Device,
    #[cfg(not(target_arch = "wasm32"))]
    timing_pool: Option<Arc<TimingPool>>,
    #[cfg(not(target_arch = "wasm32"))]
    queries: Option<Arc<TimingSlot>>,
    #[cfg(not(target_arch = "wasm32"))]
    queries_used: std::sync::atomic::AtomicBool,
    pipeline: wgpu::RenderPipeline,
    format: wgpu::TextureFormat,
    extra: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    additive: Option<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    sampler_nearest: wgpu::Sampler,
    importer: SurfaceImporter,
    draws: Vec<Prepared>,
    /// Surfaces whose place is punched out (by key), and the pipeline that does it: the video's
    /// coverage, opacity and clip, writing `dst * (1 - coverage)` to colour and alpha alike.
    punched: Vec<usize>,
    punch: Option<wgpu::RenderPipeline>,
    #[cfg(not(target_arch = "wasm32"))]
    punch_building: Option<std::sync::mpsc::Receiver<wgpu::RenderPipeline>>,
    srgb_blend: bool,
    /// Current Extended Dynamic Range headroom multiplier (`>= 1.0`, default `1.0`).
    /// Applied on floating-point linear targets when tone-mapping `Transfer::Pq` and
    /// `Transfer::Hlg`; non-float and `srgb_blend` targets always tone-map to `1.0`.
    edr_headroom: f32,
    /// The owning `Renderer`'s uploads, when it has one; queue writes otherwise.
    staging: Option<rune_staging::Staging>,
    #[cfg(test)]
    uniform_writes: std::sync::atomic::AtomicUsize,
}
#[cfg(not(target_arch = "wasm32"))]
impl Drop for SurfaceRenderer {
    fn drop(&mut self) {
        // Release the queue before joining so any in-flight completion callback won't submit
        // another timestamp resolve to a renderer that is going away.
        self.timing_queue.take();
        self.completion.stop();
    }
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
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
        Self::with_pipeline(device, format, layout, pipeline)
    }

    /// Starts compiling the renderer's pipeline on a thread of its own, and runs `done` once
    /// it's ready. The shader compiler takes hundreds of milliseconds (FXC on Windows), which
    /// on the UI thread froze a window's input and held the first picture back.
    #[doc(hidden)]
    pub fn build(device: &wgpu::Device, format: wgpu::TextureFormat, done: Box<dyn FnOnce() + Send>) -> Building {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = device;
            done();
            Building { format }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let layout = Self::bind_layout(device);
            let (sender, built) = std::sync::mpsc::sync_channel(1);
            let (punch_sender, punch) = std::sync::mpsc::sync_channel(1);
            let (device_for, layout_for) = (device.clone(), layout.clone());
            let spawned = std::thread::Builder::new().name("rune-video-pipeline".into()).spawn(move || {
                sender.send(Self::pipeline(&device_for, &layout_for, format, Blend::SourceOver)).ok();
                done();
                // A clip's layer (Windows) needs the punch; it compiles once the pictures can show.
                #[cfg(target_os = "windows")]
                punch_sender.send(Self::pipeline_with(&device_for, &layout_for, format, PUNCH)).ok();
                #[cfg(not(target_os = "windows"))]
                drop(punch_sender);
            });
            let ok = spawned.is_ok();
            Building { format, layout, built: ok.then_some(built), punch: std::sync::Mutex::new(ok.then_some(punch)) }
        }
    }

    /// The renderer `building` made, once its pipeline is ready; a build whose thread couldn't
    /// start compiles here.
    #[doc(hidden)]
    pub fn finish(device: &wgpu::Device, building: &Building) -> Option<Self> {
        #[cfg(target_arch = "wasm32")]
        {
            Some(Self::new(device, building.format))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let pipeline = match &building.built {
                Some(built) => built.try_recv().ok()?,
                None => Self::pipeline(device, &building.layout, building.format, Blend::SourceOver),
            };
            let mut renderer = Self::with_pipeline(device, building.format, building.layout.clone(), pipeline);
            // The punch arrives on this later.
            renderer.punch_building = crate::lock::lock(&building.punch).take();
            Some(renderer)
        }
    }

    fn with_pipeline(device: &wgpu::Device, format: wgpu::TextureFormat, layout: wgpu::BindGroupLayout, pipeline: wgpu::RenderPipeline) -> Self {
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
            extra: Vec::new(),
            additive: None,
            layout,
            sampler,
            sampler_nearest,
            importer: SurfaceImporter::new(device),
            draws: Vec::new(),
            punched: Vec::new(),
            punch: None,
            #[cfg(not(target_arch = "wasm32"))]
            punch_building: None,
            srgb_blend: matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm),
            edr_headroom: 1.0,
            staging: None,
            #[cfg(test)]
            uniform_writes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn bind_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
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

    /// Overrides whether video frames are output in sRGB-encoded space for blending (`true` by
    /// default for `Rgba8Unorm` and `Bgra8Unorm`; `false` by default for `*Srgb` and
    /// floating-point targets).
    ///
    /// ```no_run
    /// # fn demo(device: &wgpu::Device) {
    /// use rune_media::native_surface::SurfaceRenderer;
    ///
    /// let mut renderer = SurfaceRenderer::new(device, wgpu::TextureFormat::Rgba8UnormSrgb);
    /// renderer.set_srgb_blend(false);
    /// assert!(!renderer.srgb_blend());
    /// # }
    /// ```
    pub fn set_srgb_blend(&mut self, enabled: bool) {
        self.srgb_blend = enabled;
    }

    /// True when video frames are output in sRGB-encoded space for non-sRGB targets; false when
    /// output in linear light for `*Srgb` or floating-point targets.
    pub fn srgb_blend(&self) -> bool {
        self.srgb_blend
    }

    /// Sets the target display's current Extended Dynamic Range (EDR) headroom multiplier
    /// (`1.0` = SDR reference white at `203 cd/m²`; e.g. `16.0` on an Apple XDR display).
    ///
    /// Non-finite or `< 1.0` values clamp to `1.0`. Effective only on floating-point linear
    /// targets (`Rgba16Float`, `Rgba32Float` with `srgb_blend() == false`); SDR targets
    /// always tone-map PQ and HLG frames to `1.0`.
    pub fn set_edr_headroom(&mut self, headroom: f32) {
        self.edr_headroom = hdr::sanitize_headroom(headroom);
    }

    /// The configured Extended Dynamic Range (EDR) headroom multiplier (`>= 1.0`, default `1.0`).
    pub fn edr_headroom(&self) -> f32 {
        self.edr_headroom
    }

    #[doc(hidden)]
    pub fn set_staging(&mut self, staging: rune_staging::Staging) {
        self.staging = Some(staging);
        for p in &mut self.draws {
            p.uniform_cache.get_mut().unwrap_or_else(|e| e.into_inner()).invalidate();
        }
    }

    fn pipeline(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, format: wgpu::TextureFormat, blend: Blend) -> wgpu::RenderPipeline {
        Self::pipeline_with(device, layout, format, blend_state(blend))
    }

    fn pipeline_with(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, format: wgpu::TextureFormat, blend: wgpu::BlendState) -> wgpu::RenderPipeline {
        #[cfg(target_os = "windows")]
        if let Some(pipeline) = super::dxbc::pipeline(device, |vertex, fragment| Self::make_pipeline(device, layout, format, blend, vertex, fragment)) {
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
    pub fn add_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if format != self.format && !self.extra.iter().any(|(f, _)| *f == format) {
            self.extra.push((format, Self::pipeline(device, &self.layout, format, Blend::SourceOver)));
        }
    }

    #[doc(hidden)]
    pub fn add_plus_lighter(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.additive.as_ref().is_none_or(|(f, _)| *f != format) {
            self.additive = Some((format, Self::pipeline(device, &self.layout, format, Blend::PlusLighter)));
        }
    }

    /// Imports `surface`'s current frame onto this renderer's GPU device, sharing the
    /// per-device texture cache with [`Self::prepare`].
    ///
    /// Returns `Ok(None)` when `surface` holds no frame, `Ok(Some(_))` with the imported GPU
    /// texture plane(s) and colour/orientation metadata, or `Err` on import failure.
    pub fn surface_texture(
        &mut self,
        queue: &wgpu::Queue,
        surface: &NativeSurface,
    ) -> Result<Option<ImportedSurface>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.importer.import_with(queue, surface, Some(&self.completion))
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.importer.import_with(queue, surface)
        }
    }

    /// Transfers an existing per-device [`SurfaceImporter`] (from a compositor that sampled a
    /// surface before any `El::native_surface` built this renderer) so both paths share one cache.
    #[doc(hidden)]
    pub fn adopt_importer(&mut self, #[cfg_attr(target_arch = "wasm32", allow(unused_mut))] mut importer: SurfaceImporter) {
        #[cfg(not(target_arch = "wasm32"))]
        importer.stop_own_completion();
        self.importer = importer;
    }

    /// Advances the importer's frame generation after a plain submission that bypassed [`Self::submit`].
    #[doc(hidden)]
    pub fn note_frame_submitted(&self) {
        self.importer.note_frame_submitted();
    }

    /// Logical GPU residency snapshot for imported native-surface textures and copy pools.
    pub fn residency(&self) -> ImportResidency {
        self.importer.residency()
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn live_planes(&self) -> usize {
        self.importer.live_planes()
    }

    #[cfg(test)]
    pub(super) fn kept_bind_counts(&self) -> Vec<usize> {
        self.draws.iter().map(|d| d.binds.len()).collect()
    }

    #[cfg(all(test, target_os = "windows"))]
    pub(super) fn windows_importer(&self) -> Option<&windows::Importer> {
        self.importer.windows_importer()
    }

    #[cfg(test)]
    pub(super) fn cached_import_count(&self) -> usize {
        self.importer.cached_len()
    }

    #[cfg(test)]
    pub(super) fn uniform_writes(&self) -> usize {
        self.uniform_writes.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn timing_buffer_allocations(&self) -> usize {
        self.timing_pool
            .as_ref()
            .map_or(0, |p| p.allocated_buffers.load(std::sync::atomic::Ordering::Relaxed))
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn pooled_timing_buffers(&self) -> usize {
        self.timing_pool
            .as_ref()
            .map_or(0, |p| p.buffers.lock().unwrap_or_else(|e| e.into_inner()).len())
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    /// Punches these surfaces' places out of the window's pixels from the next `prepare` on,
    /// once the punch pipeline has compiled (`punch_ready`).
    pub fn set_punched(&mut self, keys: Vec<usize>) {
        self.punched = keys;
    }

    /// The punch pipeline has compiled. A renderer made without `build` starts compiling it here,
    /// on a thread of its own as `build` does.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn punch_ready(&mut self) -> bool {
        if self.punch.is_some() {
            return true;
        }
        if self.punch_building.is_none() {
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            let (device, layout, format) = (self.device.clone(), self.layout.clone(), self.format);
            let spawned = std::thread::Builder::new()
                .name("rune-video-punch".into())
                .spawn(move || drop(sender.send(Self::pipeline_with(&device, &layout, format, PUNCH))));
            if spawned.is_err() {
                return false;
            }
            self.punch_building = Some(receiver);
        }
        if let Some(p) = self.punch_building.as_ref().and_then(|b| b.try_recv().ok()) {
            self.punch = Some(p);
            self.punch_building = None;
        }
        self.punch.is_some()
    }
}

pub(super) fn descriptor(width: u32, height: u32, format: wgpu::TextureFormat) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("video plane"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-video"))]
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

/// Whether `device` can allocate `R16Unorm` / `Rg16Unorm` textures for 10-bit P010 planes.
pub(super) fn supports_16bit_unorm(device: &wgpu::Device) -> bool {
    if device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM) {
        return true;
    }
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if rune_gpu::metal::raw_device(device).is_some() {
        return true;
    }
    false
}

pub(super) fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    bytes: &[u8],
) -> wgpu::Texture {
    let mut desc = descriptor(width, height, format);
    desc.usage |= wgpu::TextureUsages::COPY_DST;
    let texture = device.create_texture(&desc);
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * format.block_copy_size(None).unwrap()),
            rows_per_image: None,
        },
        desc.size,
    );
    texture
}