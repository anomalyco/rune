#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
mod build;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod build_tests;
mod byte_ring;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod byte_ring_tests;
#[cfg(not(target_arch = "wasm32"))]
pub(super) mod completion;
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
mod damage;
mod external_texture;
#[cfg(test)]
mod external_texture_tests;
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
mod frame;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod frame_tests;
mod imported;
mod importer;
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
mod submit;

pub use external_texture::{
    ExternalSurface, ExternalTextureColorSpace, ExternalTextureOptions, external_texture_descriptor,
};
#[cfg(any(target_os = "windows", target_os = "linux", test))]
pub(super) use imported::copy_slot_bytes;
pub use importer::{ImportResidency, ImportedSurface, SurfaceImporter};

use super::*;
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
use importer::Imported;
use rune_core::Blend;

/// The video pass's shader; on Windows its DX12 bytecode ships precompiled (`dxbc.rs`).
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
pub(super) const WGSL: &str = include_str!("video.wgsl");

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "web-video")
))]
#[doc(hidden)]
pub struct Building(std::convert::Infallible);

/// Standalone pipeline, also used by Rune's renderer. Uninhabited on `wasm32` when the
/// `web-video` feature is disabled, so `Option<SurfaceRenderer>` is zero-sized and `video.wgsl`
/// is omitted from size-constrained web builds.
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "web-video")
))]
pub struct SurfaceRenderer(std::convert::Infallible);

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(feature = "web-video")
))]
impl SurfaceRenderer {
    pub fn new(_: &wgpu::Device, _: wgpu::TextureFormat) -> Self {
        panic!("native surfaces are unsupported on web")
    }
    #[doc(hidden)]
    pub fn build(
        _: &wgpu::Device,
        _: wgpu::TextureFormat,
        _: &[wgpu::TextureFormat],
        _: Box<dyn FnOnce() + Send>,
    ) -> Building {
        panic!("native surfaces are unsupported on web")
    }
    #[doc(hidden)]
    pub fn finish(_: &wgpu::Device, _: &Building) -> Option<Self> {
        None
    }
    pub fn set_srgb_blend(&mut self, _: bool) {
        match self.0 {}
    }
    pub fn srgb_blend(&self) -> bool {
        match self.0 {}
    }
    pub fn set_edr_headroom(&mut self, _: f32) {
        match self.0 {}
    }
    pub fn edr_headroom(&self) -> f32 {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn set_staging(&mut self, _: rune_staging::Staging) {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn has_format(&self, _: wgpu::TextureFormat) -> bool {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn ensure_format(&mut self, _: &wgpu::Device, _: wgpu::TextureFormat) {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn add_format(&mut self, _: &wgpu::Device, _: wgpu::TextureFormat) -> bool {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn add_plus_lighter(&mut self, _: &wgpu::Device, _: wgpu::TextureFormat) {
        match self.0 {}
    }
    pub fn surface_texture(
        &mut self,
        _: &wgpu::Queue,
        _: &NativeSurface,
    ) -> Result<Option<ImportedSurface>, String> {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn adopt_importer(&mut self, _: SurfaceImporter) {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn note_frame_submitted(&self) {
        match self.0 {}
    }
    /// Logical GPU residency snapshot for imported native-surface textures.
    pub fn residency(&self) -> ImportResidency {
        match self.0 {}
    }
    pub fn prepare(&mut self, _: &wgpu::Device, _: &wgpu::Queue, _: &[SurfaceDraw], _: (u32, u32)) {
        match self.0 {}
    }
    pub fn len(&self) -> usize {
        match self.0 {}
    }
    pub fn is_empty(&self) -> bool {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn draws_nothing(&self) -> bool {
        match self.0 {}
    }
    pub fn timestamp_writes(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn draw_main(
        &self,
        _: &mut wgpu::RenderPass<'_>,
        _: usize,
        _: wgpu::TextureFormat,
        _: Blend,
    ) {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn draw_isolated(
        &self,
        _: &mut wgpu::RenderPass<'_>,
        _: usize,
        _: wgpu::TextureFormat,
        _: Blend,
    ) {
        match self.0 {}
    }
    pub fn before_instance(&self, _: usize) -> u32 {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn target(&self, _: &wgpu::Queue, _: usize, _: [f32; 4]) {
        match self.0 {}
    }
    pub fn draw(&self, _: &mut wgpu::RenderPass<'_>, _: usize) {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn draw_format(&self, _: &mut wgpu::RenderPass<'_>, _: usize, _: wgpu::TextureFormat) {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn draw_blended(
        &self,
        _: &mut wgpu::RenderPass<'_>,
        _: usize,
        _: wgpu::TextureFormat,
        _: Blend,
    ) {
        match self.0 {}
    }
    pub fn trim_unused(&mut self) {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn blocks_in_place(&self) -> bool {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn active_damage_rects(&self) -> &[[u32; 4]] {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn removed_damage_rects(&self) -> &[[u32; 4]] {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn changed_before_instances(&self) -> &[u32] {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn any_draw_overlaps_i32(&self, _: &[[i32; 4]]) -> bool {
        match self.0 {}
    }
    #[doc(hidden)]
    pub fn sync_enclosing_scopes(&mut self, _: &[(u64, bool)]) -> bool {
        match self.0 {}
    }
    pub fn encode_waits(&self, _: &mut wgpu::CommandEncoder) {
        match self.0 {}
    }
    pub fn submit(&self, _: &wgpu::Queue, _: wgpu::CommandEncoder) -> wgpu::SubmissionIndex {
        match self.0 {}
    }
}

#[cfg(not(target_arch = "wasm32"))]
type BuiltPipelines = (
    wgpu::RenderPipeline,
    Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
);

/// A renderer whose pipelines compile on a thread of their own (`SurfaceRenderer::build`),
/// or synchronously on `wasm32` where OS threads are unavailable.
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
#[doc(hidden)]
pub struct Building {
    format: wgpu::TextureFormat,
    /// Deduplicated secondary target formats (`!= format`) compiled alongside `format`.
    extra_formats: Vec<wgpu::TextureFormat>,
    #[cfg(not(target_arch = "wasm32"))]
    layout: wgpu::BindGroupLayout,
    /// The compiled primary and extra pipelines, once sent; None when the thread couldn't start.
    #[cfg(not(target_arch = "wasm32"))]
    built: Option<std::sync::mpsc::Receiver<BuiltPipelines>>,
    /// The punch pipeline (`SurfaceRenderer::set_punched`), compiled next on the same thread;
    /// the renderer takes the receiver.
    #[cfg(not(target_arch = "wasm32"))]
    punch: std::sync::Mutex<Option<std::sync::mpsc::Receiver<wgpu::RenderPipeline>>>,
}

/// Compilation state of the window-hole punch pipeline for the active target format.
#[cfg(any(target_os = "windows", target_os = "macos"))]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PunchState {
    /// Compiled and ready to bind for the current target format.
    Ready,
    /// Compiling on a background thread (or awaiting initial `SurfaceRenderer` creation).
    Building,
    /// Thread spawn failed or the compiler worker exited before sending; do not spin-retry.
    Failed,
}

#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
#[derive(Default)]
struct SurfaceExtras {
    staging: Option<rune_staging::Staging>,
    byte_rings: byte_ring::ByteRingPool,
    damage: damage::SurfaceDamageTracker,
    quiet_prepares: u32,
}

#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
struct Prepared {
    drawn: std::sync::atomic::AtomicBool,
    #[cfg(target_os = "macos")]
    wait_encoded: std::sync::atomic::AtomicBool,
    /// Whether the current `imported` frame has been submitted in a drawn command buffer.
    #[cfg(target_os = "macos")]
    submitted: std::sync::atomic::AtomicBool,
    /// Release guards of previously submitted `PixelBuffer` frames replaced during `prepare`,
    /// held until the replacement frame's GPU submission completes (so callers such as Cover
    /// barriers do not observe the old frame as released before its replacement finishes).
    #[cfg(target_os = "macos")]
    superseded: std::sync::Mutex<Vec<Arc<release::ReleaseGuard>>>,
    before: u32,
    bind: wgpu::BindGroup,
    uniform: rune_staging::OwnedBuffer,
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
            .map(|start| {
                Arc::new(TimingSlot {
                    pool: self.clone(),
                    start,
                })
            })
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
        self.allocated_buffers
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
        self.pool
            .free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.start);
    }
}

/// Standalone pipeline, also used by Rune's renderer. A frame must be submitted through `submit`
/// for timing notifications; texture lifetimes are safe even with ordinary wgpu submission.
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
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
    /// Target format the window's main pass currently punches into (updated on live reblend).
    punch_format: wgpu::TextureFormat,
    /// Compiled punch pipelines keyed by target `TextureFormat`.
    punch: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    /// What a punched draw samples on macOS (`frame::stand_in`).
    stand_in: Option<Arc<Imported>>,
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
    punch_building: Option<(wgpu::TextureFormat, std::sync::mpsc::Receiver<wgpu::RenderPipeline>)>,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    punch_failed: Vec<wgpu::TextureFormat>,
    srgb_blend: bool,
    /// Current Extended Dynamic Range headroom multiplier (`>= 1.0`, default `1.0`).
    /// Applied on floating-point linear targets when tone-mapping `Transfer::Pq` and
    /// `Transfer::Hlg`; non-float and `srgb_blend` targets always tone-map to `1.0`.
    edr_headroom: f32,
    /// Lazily boxed staging handle, 2-slot `ByteFrame` texture ring, and per-surface damage state.
    /// Stored behind `Option<Box<_>>` so `SurfaceRenderer::with_pipeline` initializes `staging: None`.
    staging: Option<Box<SurfaceExtras>>,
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

#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-video"
))]
impl SurfaceRenderer {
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

    #[inline]
    fn extras_mut(&mut self) -> &mut SurfaceExtras {
        self.staging.get_or_insert_with(Default::default)
    }

    #[inline]
    fn staging_handle(&self) -> Option<&rune_staging::Staging> {
        self.staging.as_deref().and_then(|e| e.staging.as_ref())
    }

    #[doc(hidden)]
    pub fn set_staging(&mut self, staging: rune_staging::Staging) {
        self.extras_mut().staging = Some(staging);
        for p in &mut self.draws {
            p.uniform_cache
                .get_mut()
                .unwrap_or_else(|e| e.into_inner())
                .invalidate();
        }
    }

    /// Shrinks idle/unshown platform copy rings and standby `ByteFrame` texture slots down to 1,
    /// evicting matching `Prepared::binds` entries so trimmed textures release from VRAM.
    pub fn trim_unused(&mut self) {
        let shown_keys: Vec<usize> = self.draws.iter().map(|p| p.surface.key()).collect();
        let mut evicted = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        self.importer.trim_unused_with(
            |key| shown_keys.contains(&key),
            Some(&self.completion),
            &mut evicted,
        );
        if let Some(extras) = self.staging.as_deref_mut() {
            let current_gen = self.importer.current_frame_gen();
            let importer = &self.importer;
            extras.byte_rings.trim_unused(
                current_gen,
                |key| shown_keys.contains(&key),
                |tex| importer.is_cached_texture(tex),
                &mut evicted,
            );
        }
        if !evicted.is_empty() {
            for p in &mut self.draws {
                p.binds.retain(|(tex, _, _)| !evicted.contains(&tex[0]));
            }
        }
    }

    #[doc(hidden)]
    pub fn blocks_in_place(&self) -> bool {
        (self.draws.is_empty() && self.importer.has_pending_submit())
            || (cfg!(target_os = "windows") && self.draws.iter().any(|p| p.punch))
            || self
                .staging
                .as_deref()
                .is_some_and(|e| e.damage.force_whole())
    }

    #[doc(hidden)]
    pub fn active_damage_rects(&self) -> &[[u32; 4]] {
        self.staging
            .as_deref()
            .map_or(&[], |e| e.damage.active_rects())
    }

    #[doc(hidden)]
    pub fn removed_damage_rects(&self) -> &[[u32; 4]] {
        self.staging
            .as_deref()
            .map_or(&[], |e| e.damage.removed_rects())
    }

    #[doc(hidden)]
    pub fn changed_before_instances(&self) -> &[u32] {
        self.staging
            .as_deref()
            .map_or(&[], |e| e.damage.changed_befores())
    }

    #[doc(hidden)]
    pub fn any_draw_overlaps_i32(&self, rects: &[[i32; 4]]) -> bool {
        self.staging
            .as_deref()
            .is_some_and(|e| e.damage.any_draw_overlaps_i32(rects))
    }

    #[doc(hidden)]
    pub fn sync_enclosing_scopes(&mut self, scopes: &[(u64, bool)]) -> bool {
        self.staging
            .as_deref_mut()
            .is_none_or(|e| e.damage.sync_enclosing_scopes(scopes))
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
        let mut retired = None;
        let res = {
            let extras = self.staging.get_or_insert_with(Default::default);
            let staging = extras.staging.as_ref();
            let byte_rings = &mut extras.byte_rings;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.importer.import_with_pool(
                    queue,
                    staging,
                    byte_rings,
                    &mut retired,
                    surface,
                    Some(&self.completion),
                )
            }
            #[cfg(target_arch = "wasm32")]
            {
                self.importer
                    .import_with_pool(queue, staging, byte_rings, &mut retired, surface)
            }
        };
        if let Some(retired_tex) = retired {
            for p in &mut self.draws {
                p.binds.retain(|(tex, _, _)| tex[0] != retired_tex);
            }
        }
        res
    }

    /// Transfers an existing per-device [`SurfaceImporter`] (from a compositor that sampled a
    /// surface before any `El::native_surface` built this renderer) so both paths share one cache.
    #[doc(hidden)]
    pub fn adopt_importer(
        &mut self,
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))] mut importer: SurfaceImporter,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        importer.stop_own_completion();
        if let Some(extras) = self.staging.as_deref_mut() {
            extras.byte_rings.clear();
        }
        self.importer = importer;
    }

    /// Advances the importer's frame generation after a plain submission that bypassed [`Self::submit`].
    #[doc(hidden)]
    pub fn note_frame_submitted(&self) {
        if let Some(extras) = self.staging.as_deref() {
            extras.damage.mark_committed();
        }
        self.importer.note_frame_submitted();
    }

    /// Logical GPU residency snapshot for imported native-surface textures and copy pools.
    pub fn residency(&self) -> ImportResidency {
        let mut out = self.importer.residency();
        if let Some(extras) = self.staging.as_deref() {
            let (bytes, slots) = extras.byte_rings.idle_residency();
            out.allocated_bytes = out.allocated_bytes.saturating_add(bytes);
            out.evictable_bytes = out.evictable_bytes.saturating_add(bytes);
            out.allocations = out.allocations.saturating_add(slots);
        }
        out
    }

    #[cfg(test)]
    pub(super) fn byte_ring_pool(&self) -> Option<&byte_ring::ByteRingPool> {
        self.staging.as_deref().map(|e| &e.byte_rings)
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
        self.uniform_writes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn timing_buffer_allocations(&self) -> usize {
        self.timing_pool.as_ref().map_or(0, |p| {
            p.allocated_buffers
                .load(std::sync::atomic::Ordering::Relaxed)
        })
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn pooled_timing_buffers(&self) -> usize {
        self.timing_pool.as_ref().map_or(0, |p| {
            p.buffers.lock().unwrap_or_else(|e| e.into_inner()).len()
        })
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn extra_formats(&self) -> Vec<wgpu::TextureFormat> {
        self.extra.iter().map(|(f, _)| *f).collect()
    }
}

pub(super) fn descriptor(
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("video plane"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }
}

/// Whether `device` can allocate `R16Unorm` / `Rg16Unorm` textures for 10-bit P010 planes.
pub(super) fn supports_16bit_unorm(device: &wgpu::Device) -> bool {
    if device
        .features()
        .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
    {
        return true;
    }
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if rune_gpu::metal::raw_device(device).is_some() {
        return true;
    }
    false
}
