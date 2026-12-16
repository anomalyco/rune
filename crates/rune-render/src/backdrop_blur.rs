//! In-window backdrop blur (`El::backdrop_blur`, `KIND_BACKDROP_BLUR` records). Independent
//! records in the same render pass share a single pass split (`ActivePass::split`), backdrop copy,
//! and packed dual-filter pyramid (one render pass per mip level across the batch, scissored to
//! each tile). Records separated by an overlapping draw stay in distinct splits to preserve exact
//! painter order. Each record composites at its own place inside its rounded rect and clip. The
//! pyramid covers only the active packed batch, grows to fit, shrinks past 4× area hysteresis,
//! and releases after idle frames. Built on the first record; frames without one never touch it.

use super::*;

#[cfg(any(feature = "layer-effects", test))]
mod draw;
#[cfg(any(feature = "layer-effects", test))]
pub mod filter;
#[cfg(any(feature = "layer-effects", test))]
pub mod hooks;
#[cfg(any(feature = "layer-effects", test))]
pub mod pipelines;
#[cfg(any(feature = "layer-effects", test))]
pub mod plan;
#[cfg(any(feature = "layer-effects", test))]
mod prefix;

#[cfg(any(feature = "layer-effects", test))]
pub use hooks::register_backdrop_blur;
#[cfg(any(feature = "layer-effects", test))]
#[cfg(any(test, feature = "test-hooks"))]
pub use hooks::backdrop_blur_registered;

#[cfg(any(feature = "layer-effects", test))]
pub use filter::{BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw, FILTER_COMPOSITE_WGSL, filter_composite_wgsl};
#[cfg(any(feature = "layer-effects", test))]
pub use pipelines::WarmedBackdropBlur;
#[cfg(any(feature = "layer-effects", test))]
pub use plan::{LayerStep, Plan, level_scissor, plan_region};
#[cfg(any(feature = "layer-effects", test))]
#[cfg(any(test, feature = "test-hooks"))]
pub use plan::{levels, pyramid_target_size, target_capacity};

/// Rust-heap breakdown gauge tracking CPU-side [`BackdropBlur`] vectors (records, batches,
/// packed inputs, uniform staging bytes, and filter scratch).
pub static BACKDROP_BLUR_CPU_GAUGE: procwatch::Gauge =
    procwatch::Gauge::heap("rune.render.backdrop_blur_cpu");

/// Initial uniform-slot capacity for backdrop blurs in a frame. Frames with more blurred
/// elements grow the buffer so every blurred element blurs, matching CSS `backdrop-filter`.
pub const MAX_BACKDROP_BLURS: usize = 4;

/// Pyramid levels below the backdrop, the first at half resolution.
pub const MIPS: u32 = 7;
/// Uniform slot stride: the largest `min_uniform_buffer_offset_alignment` WebGPU allows.
pub const SLOT: u64 = 256;
/// Uniform slots per record: one per level for passes that read the pyramid, then the first
/// down pass, which reads the backdrop.
pub const SLOTS: usize = MIPS as usize + 1;
/// Pyramid sizes are multiples of this many half-resolution texels, so every level halves
/// exactly and small changes in a region's size don't reallocate.
pub const STEP: u32 = 1 << (MIPS - 1);
/// Standard deviation in device pixels of the pyramid's blur when its up chain starts at level
/// `n` at full weight (`n = 0`: the half-resolution downsample alone). Measured from the
/// filters' line spread; each level doubles it, and a crossfade mixes variances linearly.
pub const SIGMAS: [f32; MIPS as usize] = [1.58, 4.53, 9.62, 19.51, 39.15, 78.36, 156.2];

/// Jimenez 13-tap downsample kernel (`backdrop_blur.wgsl::fs_down`), summing with the canonical
/// weights derived into `rune_paint::shader_consts` and preserving negative wide-gamut and
/// `> 1.0` extended-range float channels without clamping.
///
/// Tap order `[a, b, c, d, e, f, g, h, i, j, k, l, m]`:
/// - Row `-2`: `a (-2,-2)`, `b (0,-2)`, `c (+2,-2)`
/// - Row `-1`: `d (-1,-1)`, `e (+1,-1)`
/// - Row `0`:  `f (-2, 0)`, `g (0, 0)`, `h (+2, 0)`
/// - Row `+1`: `i (-1,+1)`, `j (+1,+1)`
/// - Row `+2`: `k (-2,+2)`, `l (0,+2)`, `m (+2,+2)`
#[inline]
pub fn jimenez_down13(taps: [[f32; 4]; 13]) -> [f32; 4] {
    let [a, b, c, d, e, f, g, h, i, j, k, l, m] = taps;
    let inner = shader_consts::BACKDROP_DOWN_INNER_WEIGHT;
    let outer = shader_consts::BACKDROP_DOWN_OUTER_WEIGHT;
    std::array::from_fn(|ch| {
        (d[ch] + e[ch] + i[ch] + j[ch]) * inner
            + (a[ch] + b[ch] + g[ch] + f[ch]) * outer
            + (b[ch] + c[ch] + h[ch] + g[ch]) * outer
            + (f[ch] + g[ch] + l[ch] + k[ch]) * outer
            + (g[ch] + h[ch] + m[ch] + l[ch]) * outer
    })
}

#[cfg(any(feature = "layer-effects", test))]
/// The down and up passes' shader (`backdrop_blur.wgsl`).
pub const BLUR_WGSL: &str = super::uber_wgsl::BACKDROP_BLUR;

#[cfg(any(feature = "layer-effects", test))]
/// The composite's shader: the clip helpers, then `backdrop_composite.wgsl`.
pub fn composite_wgsl() -> String { [CLIP_WGSL, "\n", super::uber_wgsl::BACKDROP_COMPOSITE].concat() }

#[cfg(any(feature = "layer-effects", test))]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Level {
    /// x: share of the coarser level in an up pass.
    pub w: [f32; 4],
    /// The region's bounds in the source's uv, clamping every tap.
    pub region: [f32; 4],
    /// Source uv from target uv: `uv * xy + zw`.
    pub map: [f32; 4],
    /// Where the pyramid sits, in window device pixels: origin xy, extent zw. Level 0 of each
    /// slot carries it for the composite.
    pub place: [f32; 4],
}

#[cfg(any(feature = "layer-effects", test))]
const _: () = {
    assert!(std::mem::size_of::<Level>() == 64);
    assert!(std::mem::offset_of!(Level, w) == 0);
    assert!(std::mem::offset_of!(Level, region) == 16);
    assert!(std::mem::offset_of!(Level, map) == 32);
    assert!(std::mem::offset_of!(Level, place) == 48);
};
#[cfg(any(feature = "layer-effects", test))]
crate::pod::impl_pod_zeroable!(Level { w: [f32; 4], region: [f32; 4], map: [f32; 4], place: [f32; 4] });

#[cfg(any(feature = "layer-effects", test))]
static NEXT_PYRAMID_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
#[cfg(any(feature = "layer-effects", test))]
static NEXT_PYRAMID_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(any(feature = "layer-effects", test))]
/// One record's pyramid run, prepared with its uniforms and batch placement.
#[derive(Clone, Copy)]
pub struct Record {
    pub at: u32,
    pub slot: usize,
    pub batch: u32,
    /// Index of this record inside `BackdropBlur::batch_members` / `batch_regions`.
    pub batch_pos: u32,
    /// The up chain starts at this level (at least 1).
    pub levels: usize,
    /// Blend share of the coarsest level `levels`.
    pub share: f32,
    /// Window device pixels blurred: the rect plus the blur's reach, inside the viewport.
    pub region: [f32; 4],
    /// The tile's window origin, aligned to a texel of level `levels` (shifted left/up by
    /// `2 << levels` for interior packed tiles so bilinear taps never cross tile boundaries).
    pub origin: [f32; 2],
    /// Level-0 offset inside the shared pyramid texture (multiples of `STEP`).
    pub tile_origin: [u32; 2],
    /// Level-0 dimensions of this tile (positive multiples of `STEP`).
    pub tile_size: [u32; 2],
    /// Whether this record shares its pyramid with at least one sibling in its batch.
    pub batched: bool,
    /// Optional dynamic uniform slot inside `BackdropFilterGpu::uniforms` for non-identity filters.
    pub filter_slot: Option<usize>,
    /// Whether the active colour matrix leaves alpha unchanged (`a' == a`).
    pub filter_preserves_alpha: bool,
}

#[cfg(any(feature = "layer-effects", test))]
impl Record {
    pub(crate) fn cache_key(&self) -> plan::CachedRecord {
        plan::CachedRecord {
            at: self.at,
            levels: self.levels as u8,
            batched: self.batched,
            share_bits: damaged::f32_bits(self.share),
            region_bits: damaged::f32x4_bits(self.region),
            origin_bits: [damaged::f32_bits(self.origin[0]), damaged::f32_bits(self.origin[1])],
            tile_origin: self.tile_origin,
            tile_size: self.tile_size,
        }
    }
}

#[cfg(any(feature = "layer-effects", test))]
/// Fail-closed signature of everything rendered into the root pass up to the final
/// `KIND_BACKDROP_BLUR` record of a single root-pass batch, used to reuse a confirmed GPU
/// pyramid across whole-frame `ActivePass::Owned` redraws when only foreground content after
/// the blur changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackdropPrefixSig {
    pub viewport: (u32, u32),
    pub pyramid_size: [u32; 2],
    pub pyramid_gen: u64,
    pub srgb_blend: bool,
    pub byte_source: bool,
    pub fade_stops: [u32; 2],
    pub uber_key: super::pipelines::cache::UberKey,
    pub atlas_gen: u64,
    pub prefix_len: u32,
    pub hash: (u64, u64),
}

#[cfg(any(feature = "layer-effects", test))]
#[derive(Clone, Copy)]
pub struct Batch {
    /// Exclusive end index inside `BackdropBlur::batch_members` / `batch_regions`.
    pub end: u32,
}

#[cfg(any(feature = "layer-effects", test))]
pub struct EncodedBatch {
    pub epoch: u64,
    pub format: rune_gpu::TextureFormat,
    pub in_layer: bool,
    pub clear_bits: Option<[u64; 4]>,
    pub prefix_sig: Option<BackdropPrefixSig>,
    pub lost_gen: u64,
    pub error_gen: u64,
    pub records: Vec<plan::CachedRecord>,
}

#[cfg(any(feature = "layer-effects", test))]
pub struct Pyramid {
    /// Monotonic rebuild generation so lazy filter bind groups track `up[0]` lifetime.
    pub generation: u64,
    /// Level 0 in texels; level m is `size >> m`.
    pub size: [u32; 2],
    /// Backing multi-mip textures kept so `wasm32` destroys them immediately when rebuilt/dropped.
    pub _down_texture: rune_staging::OwnedTexture,
    pub _up_texture: rune_staging::OwnedTexture,
    /// Frozen at build: `MIPS` down views and `(MIPS - 1).max(1)` up views.
    pub down: Box<[rune_gpu::TextureView]>,
    pub up: Box<[rune_gpu::TextureView]>,
    /// The down pass into level m + 1 reads level m.
    pub down_binds: Box<[rune_gpu::BindGroup]>,
    /// The up pass into level m reads down level m + 1 (where the chain starts) or up level m + 1.
    pub up_binds: Box<[(rune_gpu::BindGroup, Option<rune_gpu::BindGroup>)]>,
    /// Up level 0, what the composite samples.
    pub result: rune_gpu::BindGroup,
    /// 1x1 opaque white texture bound with `result_layout` so the composite shader emits
    /// `vec4(cov)` when attenuating translucent destinations before adding the blurred sample.
    pub mask: rune_gpu::BindGroup,
    /// Lock-free encode/submission synchronization confirming `up[0]` residency on the GPU.
    pub encode_sync: std::sync::Arc<crate::layers::encode::TargetEncodeSync>,
    /// Exact single-batch contents currently resident in `up[0]` (`None` until encoded).
    pub encoded: std::sync::Mutex<Option<EncodedBatch>>,
}

#[cfg(any(feature = "layer-effects", test))]
pub struct BackdropBlur {
    pub warmed: WarmedBackdropBlur,
    pub _dummy_texture: rune_staging::OwnedTexture,
    pub dummy: rune_gpu::TextureView,
    pub white: rune_staging::OwnedTexture,
    pub white_view: rune_gpu::TextureView,
    pub white_uploaded: bool,
    pub uniforms: rune_staging::OwnedBuffer,
    pub capacity: usize,
    pub pyramid: Option<Pyramid>,
    /// Releases `pyramid` after `BACKDROP_IDLE_FRAMES` consecutive prepared frames with no blur.
    pub pyramid_retention: pass::BackdropRetention,
    /// The down pass into level 0, reading the pooled backdrop of each format.
    pub first: Vec<(rune_gpu::TextureFormat, rune_gpu::BindGroup)>,
    pub records: Vec<Record>,
    pub batches: Vec<Batch>,
    /// Indices into `records`, grouped contiguously by batch in ascending `at` order.
    pub batch_members: Vec<u32>,
    /// Window device-pixel blur regions parallel to `batch_members` (for zero-alloc `split` copies).
    pub batch_regions: Vec<[f32; 4]>,
    pub inputs: Vec<plan::PreparedInput>,
    pub surface_positions: Vec<u32>,
    pub levels: Vec<u8>,
    /// Fail-closed signature of the prepared single-batch root prefix (`None` when ineligible).
    pub prepared_prefix_sig: Option<BackdropPrefixSig>,
    /// `PageBindings::image_mutation_gen()` captured when `prepared_prefix_sig` was computed.
    pub prepared_image_gen: u64,
    /// Whether an earlier `flush_uploads` remained unsubmitted when this frame prepared.
    pub prev_unsubmitted_flush: bool,
    /// Lazily allocated colour-matrix composite pipelines and uniforms (none on plain blurs).
    pub filter: Option<filter::BackdropFilterGpu>,
    pub cpu_gauge: procwatch::Lease,
    #[cfg(any(test, feature = "test-hooks"))]
    pub encoded_passes: std::sync::atomic::AtomicU64,
}

#[cfg(any(feature = "layer-effects", test))]
impl BackdropBlur {
    pub fn from_warmed(device: &rune_gpu::Device, warmed: WarmedBackdropBlur) -> Self {
        hooks::register_backdrop_blur();
        let _dummy_texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("backdrop blur stand-in"),
            size: rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: warmed.format,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
        let dummy = _dummy_texture.create_view(&Default::default());
        let white = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("backdrop blur mask white"),
            size: rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba8Unorm,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        }));
        let white_view = white.create_view(&Default::default());
        let capacity = MAX_BACKDROP_BLURS;
        let uniforms = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("backdrop blur levels"),
            size: (capacity * SLOTS) as u64 * SLOT,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let mut out = BackdropBlur {
            warmed, _dummy_texture, dummy, white, white_view, white_uploaded: false, uniforms, capacity,
            pyramid: None, pyramid_retention: pass::BackdropRetention::Active,
            first: Vec::new(), records: Vec::new(), batches: Vec::new(), batch_members: Vec::new(),
            batch_regions: Vec::new(), inputs: Vec::new(), surface_positions: Vec::new(), levels: Vec::new(),
            prepared_prefix_sig: None, prepared_image_gen: 0, prev_unsubmitted_flush: false, filter: None,
            cpu_gauge: procwatch::Lease::empty(&BACKDROP_BLUR_CPU_GAUGE),
            #[cfg(any(test, feature = "test-hooks"))]
            encoded_passes: std::sync::atomic::AtomicU64::new(0),
        };
        out.sync_cpu_gauge();
        out
    }

    pub fn new(device: &rune_gpu::Device, uber: &rune_gpu::BindGroupLayout, uber_key: super::pipelines::cache::UberKey, format: rune_gpu::TextureFormat) -> Self {
        Self::from_warmed(device, WarmedBackdropBlur::new(device, uber, uber_key, format))
    }

    fn levels_binding(&self) -> rune_gpu::BindingResource<'_> {
        rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
            buffer: &self.uniforms,
            offset: 0,
            size: rune_gpu::BufferSize::new(std::mem::size_of::<Level>() as u64),
        })
    }

    fn level_bind(&self, device: &rune_gpu::Device, src: &rune_gpu::TextureView, fine: &rune_gpu::TextureView) -> rune_gpu::BindGroup {
        device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("backdrop blur level"),
            layout: &self.warmed.level_layout,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(src) },
                rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::TextureView(fine) },
                rune_gpu::BindGroupEntry { binding: 2, resource: rune_gpu::BindingResource::Sampler(&self.warmed.sampler) },
                rune_gpu::BindGroupEntry { binding: 3, resource: self.levels_binding() },
            ],
        })
    }

    /// Drops the blur pyramid and its per-frame scratch buffers while leaving live backdrop source
    /// bindings intact.
    pub fn drop_pyramid(&mut self) {
        self.pyramid = None;
        if let Some(f) = &mut self.filter { f.drop_result(); }
        self.pyramid_retention = pass::BackdropRetention::Active;
        self.records = Vec::new();
        self.inputs = Vec::new();
        self.surface_positions = Vec::new();
        self.batches = Vec::new();
        self.batch_members = Vec::new();
        self.batch_regions = Vec::new();
        self.levels = Vec::new();
        self.prepared_prefix_sig = None;
        self.prepared_image_gen = 0;
        self.prev_unsubmitted_flush = false;
        self.sync_cpu_gauge();
    }

    /// Drops the cached source bind group for `format` when its pooled backdrop texture is freed,
    /// so `wgpu` does not keep the dropped texture alive through `first`.
    pub fn unbind_backdrop(&mut self, format: rune_gpu::TextureFormat) {
        self.first.retain(|(f, _)| *f != format);
    }

    #[inline]
    pub fn has_backdrop_binding(&self, format: rune_gpu::TextureFormat) -> bool {
        self.first.iter().any(|(f, _)| *f == format)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn pyramid_size(&self) -> Option<[u32; 2]> {
        self.pyramid.as_ref().map(|p| p.size)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn batch_count(&self) -> usize {
        self.batches.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn planned_pyramid_passes(&self) -> usize {
        let mut start = 0usize;
        let mut total = 0usize;
        for b in &self.batches {
            let end = b.end as usize;
            if let Some(max_n) = self.batch_members[start..end].iter().map(|&i| self.records[i as usize].levels).max() {
                total += plan::batch_pyramid_passes(max_n);
            }
            start = end;
        }
        total
    }

    /// Whether this `BackdropBlur` holds no active records and no live blur pyramid, so idle
    /// rest (`Renderer::give_back`) or active trim (`Renderer::trim_unused`) may drop its
    /// persistent GPU handles (`white`, `dummy`, `uniforms`) while compiled pipelines stay warm
    /// in the device pipeline cache.
    #[inline]
    pub fn is_idle(&self) -> bool {
        self.records.is_empty() && self.pyramid.is_none()
    }

    /// Drops the pyramid and the bindings of the pooled backdrops, which `Renderer::give_back`
    /// drops; the next blurred frame makes them again.
    pub fn give_back(&mut self) {
        self.drop_pyramid();
        self.first = Vec::new();
        self.sync_cpu_gauge();
    }

    /// Estimated retained Rust-heap capacity of CPU-side vectors on this `BackdropBlur`.
    pub fn cpu_heap_bytes(&self) -> usize {
        let filter_bytes = self.filter.as_ref().map_or(0, filter::BackdropFilterGpu::cpu_heap_bytes);
        self.warmed.composites.capacity()
            * std::mem::size_of::<(rune_gpu::TextureFormat, crate::pipelines::cache::BackdropCompositePipelines)>()
            + self.first.capacity() * std::mem::size_of::<(rune_gpu::TextureFormat, rune_gpu::BindGroup)>()
            + self.records.capacity() * std::mem::size_of::<Record>()
            + self.batches.capacity() * std::mem::size_of::<Batch>()
            + self.batch_members.capacity() * std::mem::size_of::<u32>()
            + self.batch_regions.capacity() * std::mem::size_of::<[f32; 4]>()
            + self.inputs.capacity() * std::mem::size_of::<plan::PreparedInput>()
            + self.surface_positions.capacity() * std::mem::size_of::<u32>()
            + self.levels.capacity()
            + filter_bytes
    }

    /// Syncs the `rune.render.backdrop_blur_cpu` heap lease when `procwatch::gauges_enabled()`.
    pub fn sync_cpu_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.cpu_heap_bytes();
            self.cpu_gauge.set(bytes);
        }
    }

    /// Returns `(pyramid_bytes, pyramid_allocs, persistent_bytes, persistent_used_bytes, persistent_allocs)`.
    pub fn residency_bytes(&self) -> (u64, u32, u64, u64, u32) {
        let (pyr_bytes, pyr_allocs, stand_ins, uniforms, filter_allocs) = self.gpu_parts();
        let filter_used = (self.records.iter().filter(|r| r.filter_slot.is_some()).count() as u64).saturating_mul(SLOT);
        let uniforms_used = ((self.records.len().saturating_mul(SLOTS)) as u64).saturating_mul(SLOT).saturating_add(filter_used).min(uniforms);
        (pyr_bytes, pyr_allocs, uniforms.saturating_add(stand_ins), uniforms_used.saturating_add(stand_ins), 3 + filter_allocs)
    }

    /// Returns `(texture_bytes, texture_count, uniform_buffer_bytes, uniform_buffer_count)`.
    pub fn gpu_resource_bytes(&self) -> (u64, u32, u64, u32) {
        let (pyr_bytes, pyr_allocs, stand_ins, uniforms, filter_allocs) = self.gpu_parts();
        (pyr_bytes.saturating_add(stand_ins), pyr_allocs.saturating_add(2), uniforms, 1 + filter_allocs)
    }

    fn gpu_parts(&self) -> (u64, u32, u64, u64, u32) {
        let bpp = u64::from(self.warmed.format.block_copy_size(None).unwrap_or(4));
        let (pyr_bytes, pyr_allocs) = self.pyramid.as_ref().map_or((0, 0), |p| {
            let down = super::residency::mip_chain_bytes(p.size[0], p.size[1], p.down.len() as u32, 1, bpp);
            let up = super::residency::mip_chain_bytes(p.size[0], p.size[1], p.up.len() as u32, 1, bpp);
            (down.saturating_add(up), 2)
        });
        let (filter_bytes, filter_allocs) = self.filter.as_ref().map_or((0, 0), |f| (f.uniforms.size(), 1));
        (pyr_bytes, pyr_allocs, super::residency::texture_logical_bytes(&self.white).saturating_add(bpp), self.uniforms.size().saturating_add(filter_bytes), filter_allocs)
    }

    /// Drops the retained composite `ShaderModule` while keeping compiled composite pipelines.
    pub fn drop_shader_module(&mut self) {
        self.warmed.drop_shader_module();
        if let Some(f) = &mut self.filter { f.drop_shader_module(); }
    }

    /// Points the first down pass at the pooled backdrop of `format` (new or resized).
    pub fn bind_backdrop(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat, view: &rune_gpu::TextureView) {
        let bind = self.level_bind(device, view, &self.dummy);
        match self.first.iter_mut().find(|(f, _)| *f == format) {
            Some(slot) => slot.1 = bind,
            None => { self.first.push((format, bind)); self.sync_cpu_gauge(); }
        }
    }

    pub fn ensure_composite(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        let before = self.warmed.composites.capacity() + self.filter.as_ref().map_or(0, |f| f.composites.capacity());
        self.warmed.ensure_composite(device, format);
        if let Some(f) = &mut self.filter { f.ensure_composite(device, format); }
        let after = self.warmed.composites.capacity() + self.filter.as_ref().map_or(0, |f| f.composites.capacity());
        if after != before { self.sync_cpu_gauge(); }
    }

    /// Grows the level uniform buffer when a frame holds more than `self.capacity` blur records,
    /// rebuilding the bind groups that reference it. Returns the usable slot capacity.
    #[inline]
    fn ensure_capacity(&mut self, device: &rune_gpu::Device, count: usize, backdrops: &[pass::Backdrop]) -> usize {
        if count <= self.capacity {
            return self.capacity;
        }
        self.grow_capacity_cold(device, count, backdrops)
    }

    #[cold]
    #[inline(never)]
    fn grow_capacity_cold(&mut self, device: &rune_gpu::Device, count: usize, backdrops: &[pass::Backdrop]) -> usize {
        let target = plan::target_capacity(self.capacity, count, device.limits().max_buffer_size);
        if target <= self.capacity {
            return self.capacity;
        }
        let stride = SLOTS as u64 * SLOT;
        self.uniforms = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("backdrop blur levels"),
            size: target as u64 * stride,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }).into();
        self.capacity = target;
        // Pyramid and backdrop bind groups reference `self.uniforms`; drop the pyramid so
        // `ensure_pyramid` recreates it, and rebind every pooled backdrop against the new buffer.
        self.pyramid = None;
        self.first.clear();
        for bd in backdrops {
            self.bind_backdrop(device, bd.format, &bd.view);
        }
        self.capacity
    }

    /// Makes the pyramid's level 0 fit `need` texels (in `STEP`s), shrinking back to `need` when
    /// `have` exceeds four times `need`'s area (matching `Renderer::backdrop_frame`).
    #[inline]
    fn ensure_pyramid(&mut self, device: &rune_gpu::Device, need: [u32; 2], cap: [u32; 2]) {
        let have = self.pyramid.as_ref().map(|p| p.size);
        let size = plan::pyramid_target_size(have, need, cap);
        if have == Some(size) {
            return;
        }
        self.rebuild_pyramid_cold(device, size);
    }

    #[cold]
    #[inline(never)]
    fn rebuild_pyramid_cold(&mut self, device: &rune_gpu::Device, size: [u32; 2]) {
        let chain = |label, mips: u32| {
            let t = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some(label),
                size: rune_gpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: mips,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: self.warmed.format,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            }));
            let views = (0..mips)
                .map(|m| t.create_view(&rune_gpu::TextureViewDescriptor { base_mip_level: m, mip_level_count: Some(1), ..Default::default() }))
                .collect::<Box<[_]>>();
            (t, views)
        };
        let ((_down_texture, down), (_up_texture, up)) = (
            chain("backdrop blur down", MIPS),
            chain("backdrop blur up", (MIPS - 1).max(1)),
        );
        let m = down.len();
        let down_binds = (1..m).map(|k| self.level_bind(device, &down[k - 1], &self.dummy)).collect();
        let up_binds = (0..m.saturating_sub(1))
            .map(|k| (self.level_bind(device, &down[k + 1], &down[k]), (k + 2 < m).then(|| self.level_bind(device, &up[k + 1], &down[k]))))
            .collect();
        let result_bind = |label, view| device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.warmed.result_layout,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(view) },
                rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&self.warmed.sampler) },
                rune_gpu::BindGroupEntry { binding: 2, resource: self.levels_binding() },
            ],
        });
        let result = result_bind("backdrop blur result", &up[0]);
        let mask = result_bind("backdrop blur mask", &self.white_view);
        let generation = NEXT_PYRAMID_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(f) = &mut self.filter { f.drop_result(); }
        self.pyramid = Some(Pyramid {
            generation,
            size,
            _down_texture,
            _up_texture,
            down,
            up,
            down_binds,
            up_binds,
            result,
            mask,
            encode_sync: std::sync::Arc::new(crate::layers::encode::TargetEncodeSync::default()),
            encoded: std::sync::Mutex::new(None),
        });
    }

    fn record_matches_pyramid(
        &self,
        record: &Record,
        format: rune_gpu::TextureFormat,
        expected_epoch: u64,
        (lost_gen, error_gen, device_lost): (u64, u64, bool),
    ) -> bool {
        if self.batches.len() != 1
            || self.prev_unsubmitted_flush
            || device_lost
            || !self.has_backdrop_binding(format)
        {
            return false;
        }
        let Some(pyramid) = &self.pyramid else { return false };
        if !pyramid.encode_sync.is_confirmed() {
            return false;
        }
        let guard = pyramid.encoded.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_ref() else { return false };
        if enc.in_layer
            || enc.format != format
            || enc.epoch != expected_epoch
            || enc.lost_gen != lost_gen
            || enc.error_gen != error_gen
        {
            return false;
        }
        let key = record.cache_key();
        enc.records.binary_search_by_key(&key.at, |r| r.at).ok().is_some_and(|i| enc.records[i] == key)
    }

    /// Records one down pass and one up pass per mip level across all `members` of a batch,
    /// scissoring each member to its disjoint tile inside the shared pyramid texture.
    /// Returns `true` when the batch was encoded, or `false` when encoding was skipped.
    #[allow(clippy::too_many_arguments)]
    fn encode_batch(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        encode_tracker: &crate::layers::encode::EncodeTracker,
        format: rune_gpu::TextureFormat,
        in_layer: bool,
        members: &[u32],
        clear_bits: Option<[u64; 4]>,
        prefix_sig: Option<BackdropPrefixSig>,
        ctx: crate::layers::descriptor::DescriptorCtx,
    ) -> bool {
        let Some(pyramid) = &self.pyramid else {
            if crate::gpu_log_enabled() {
                log_encode_batch_fallback("missing pyramid", format, in_layer, &self.first, members.len());
            }
            return false;
        };
        let Some((_, first)) = self.first.iter().find(|(f, _)| *f == format) else {
            if crate::gpu_log_enabled() {
                log_encode_batch_fallback("missing first backdrop bind", format, in_layer, &self.first, members.len());
            }
            return false;
        };
        let Some(max_n) = members.iter().map(|&idx| self.records[idx as usize].levels).max() else {
            if crate::gpu_log_enabled() {
                log_encode_batch_fallback("empty batch members", format, in_layer, &self.first, 0);
            }
            return false;
        };
        fn open_pass<'e>(encoder: &'e mut rune_gpu::CommandEncoder, dst: &rune_gpu::TextureView) -> rune_gpu::RenderPass<'e> {
            encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("backdrop blur"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: dst,
                    depth_slice: None,
                    resolve_target: None,
                    // Taps never read past each tile's scissor, so nothing outside needs loading.
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            })
        }
        for m in 0..=max_n {
            let mut pass = open_pass(encoder, &pyramid.down[m]);
            pass.set_pipeline(&self.warmed.down);
            let bind = if m == 0 { first } else { &pyramid.down_binds[m - 1] };
            let uniform = if m == 0 { MIPS as usize } else { m };
            for &idx in members {
                let record = &self.records[idx as usize];
                if record.levels < m { continue; }
                let (x, y, w, h) = plan::tile_level_scissor(
                    record.region, record.origin, record.tile_origin, record.tile_size,
                    pyramid.size, record.batched, m,
                );
                pass.set_scissor_rect(x, y, w, h);
                pass.set_bind_group(0, bind, &[((record.slot * SLOTS + uniform) as u64 * SLOT) as u32]);
                pass.draw(0..3, 0..1);
            }
        }
        for m in (0..max_n).rev() {
            let (from_down, from_up) = &pyramid.up_binds[m];
            let mut pass = open_pass(encoder, &pyramid.up[m]);
            pass.set_pipeline(&self.warmed.up);
            for &idx in members {
                let record = &self.records[idx as usize];
                if m >= record.levels { continue; }
                let bind = if m + 1 == record.levels { from_down } else { from_up.as_ref().unwrap() };
                let (x, y, w, h) = plan::tile_level_scissor(
                    record.region, record.origin, record.tile_origin, record.tile_size,
                    pyramid.size, record.batched, m,
                );
                pass.set_scissor_rect(x, y, w, h);
                pass.set_bind_group(0, bind, &[((record.slot * SLOTS + m) as u64 * SLOT) as u32]);
                pass.draw(0..3, 0..1);
            }
        }
        let prefix_sig = (!pyramid.encode_sync.has_unsubmitted_readers()).then_some(prefix_sig).flatten();
        let seq = encode_tracker.alloc_seq();
        pyramid.encode_sync.on_record(seq);
        encode_tracker.record_encoder(encoder, vec![(std::sync::Arc::clone(&pyramid.encode_sync), seq)]);
        #[cfg(any(test, feature = "test-hooks"))]
        self.encoded_passes.fetch_add(plan::batch_pyramid_passes(max_n) as u64, std::sync::atomic::Ordering::Relaxed);
        let epoch = NEXT_PYRAMID_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let keys = members
            .iter()
            .map(|&idx| self.records[idx as usize].cache_key());
        let mut encoded = pyramid.encoded.lock().unwrap_or_else(|e| e.into_inner());
        // Reuse the previous batch's record buffer: a blurred frame re-encodes every frame.
        match encoded.as_mut() {
            Some(enc) => {
                enc.epoch = epoch;
                enc.format = format;
                enc.in_layer = in_layer;
                enc.clear_bits = clear_bits;
                enc.prefix_sig = prefix_sig;
                enc.lost_gen = ctx.lost_gen;
                enc.error_gen = ctx.error_gen;
                enc.records.clear();
                enc.records.extend(keys);
            }
            None => {
                *encoded = Some(EncodedBatch {
                    epoch,
                    format,
                    in_layer,
                    clear_bits,
                    prefix_sig,
                    lost_gen: ctx.lost_gen,
                    error_gen: ctx.error_gen,
                    records: keys.collect(),
                })
            }
        }
        true
    }
}

#[cfg(any(feature = "layer-effects", test))]
#[cold]
#[inline(never)]
fn log_encode_batch_fallback(
    reason: &'static str,
    format: rune_gpu::TextureFormat,
    in_layer: bool,
    first: &[(rune_gpu::TextureFormat, rune_gpu::BindGroup)],
    members: usize,
) {
    crate::gpu_log_fallback_once(("backdrop_blur::encode_batch", reason, format, in_layer), || {
        let bound: Vec<rune_gpu::TextureFormat> = first.iter().map(|(f, _)| *f).collect();
        format!(
            "rune: backdrop_blur encode_batch skipped ({reason}: format={format:?}, in_layer={in_layer}, members={members}, bound_formats={bound:?})"
        )
    });
}

#[cfg(any(feature = "layer-effects", test))]
/// Writes the `SLOTS` dynamic uniform entries for `record` into `dst` and returns the record's
/// `place` vector (`[virt_origin.x, virt_origin.y, extent.x, extent.y]`).
pub(crate) fn write_record_uniforms(dst: &mut [u8], record: &Record, share: f32, pyramid_size: [u32; 2], corner: [f32; 2], held: [f32; 2]) -> [f32; 4] {
    let extent = [pyramid_size[0] as f32 * 2.0, pyramid_size[1] as f32 * 2.0];
    let virt_origin = [
        record.origin[0] - record.tile_origin[0] as f32 * 2.0,
        record.origin[1] - record.tile_origin[1] as f32 * 2.0,
    ];
    let inside = [
        (record.region[0] - virt_origin[0]) / extent[0],
        (record.region[1] - virt_origin[1]) / extent[1],
        (record.region[2] - virt_origin[0]) / extent[0],
        (record.region[3] - virt_origin[1]) / extent[1],
    ];
    let place = [virt_origin[0], virt_origin[1], extent[0], extent[1]];
    let inset = |lo: f32, hi: f32, c: f32, h: f32| {
        let a = (lo.floor() - c + 0.5).max(0.5);
        let b = (hi.ceil() - c - 0.5).min(h - 0.5);
        if a <= b { (a / h, b / h) } else { let mid = (a + b) * 0.5 / h; (mid, mid) }
    };
    for m in 0..SLOTS {
        // The first down pass reads the pooled backdrop, which holds the window from
        // `corner` for `held` pixels; the rest read the pyramid.
        let (region, map) = if m == MIPS as usize {
            let (rx0, rx1) = inset(record.region[0], record.region[2], corner[0], held[0]);
            let (ry0, ry1) = inset(record.region[1], record.region[3], corner[1], held[1]);
            (
                [rx0, ry0, rx1, ry1],
                [
                    extent[0] / held[0],
                    extent[1] / held[1],
                    (virt_origin[0] - corner[0]) / held[0],
                    (virt_origin[1] - corner[1]) / held[1],
                ],
            )
        } else {
            (inside, [1.0, 1.0, 0.0, 0.0])
        };
        let level = Level {
            w: [if m + 1 == record.levels { share } else { 1.0 }, 0.0, 0.0, 0.0],
            region,
            map,
            place,
        };
        let at = (record.slot * SLOTS + m) * SLOT as usize;
        dst[at..at + std::mem::size_of::<Level>()].copy_from_slice(bytemuck::bytes_of(&level));
    }
    place
}

#[cfg(not(any(feature = "layer-effects", test)))]
#[allow(dead_code)]
mod stub {
    use std::hash::{Hash, Hasher};

    use super::{Instance, MIPS, Renderer, SIGMAS, STEP};
    use crate::ActivePass;

    pub mod hooks {
        use super::WarmedBackdropBlur;
        use super::BackdropBlur;
        use crate::{Instance, Renderer};

        pub(crate) struct BackdropBlurHooks {
            pub(crate) has_active_backdrop_blur: fn(&Renderer, (u32, u32), bool) -> bool,
        }

        #[inline]
        pub fn register_backdrop_blur() {}

        #[inline(always)]
        pub(crate) fn get() -> Option<&'static BackdropBlurHooks> {
            None
        }

        #[inline]
        pub(crate) fn from_warmed(
            _device: &rune_gpu::Device,
            _warmed: WarmedBackdropBlur,
        ) -> Option<BackdropBlur> {
            None
        }

        #[inline]
        pub(crate) fn bind_backdrop(
            _blur: &mut BackdropBlur,
            _device: &rune_gpu::Device,
            _format: rune_gpu::TextureFormat,
            _view: &rune_gpu::TextureView,
        ) {
        }

        #[inline]
        pub(crate) fn unbind_backdrop(_blur: &mut BackdropBlur, _format: rune_gpu::TextureFormat) {}

        #[inline]
        pub(crate) fn ensure_composite(
            _blur: &mut BackdropBlur,
            _device: &rune_gpu::Device,
            _format: rune_gpu::TextureFormat,
        ) {
        }

        #[inline]
        pub(crate) fn drop_pyramid(_blur: &mut BackdropBlur) {}

        #[inline]
        pub(crate) fn give_back(_blur: &mut BackdropBlur) {}

        #[inline]
        pub(crate) fn drop_shader_module(_blur: &mut BackdropBlur) {}
    }

    pub mod filter {
        use super::{Hash, Hasher};
        use super::super::SLOT;

        pub const BACKDROP_FILTER_PARAM: f32 = 1.0;

        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct BackdropFilterDraw {
            pub instance: u32,
            pub matrix: rune_core::ColorMatrix,
            pub state_hash: u64,
        }

        impl BackdropFilterDraw {
            #[inline]
            pub fn new(instance: u32, matrix: rune_core::ColorMatrix) -> Self {
                let matrix = matrix.canonicalize();
                let mut h = rune_motion::Fx::default();
                matrix.hash(&mut h);
                Self { instance, matrix, state_hash: h.finish() }
            }
        }

        #[repr(C)]
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct BackdropCompositeUniform {
            pub place: [f32; 4],
            pub r_row: [f32; 4],
            pub g_row: [f32; 4],
            pub b_row: [f32; 4],
            pub a_row: [f32; 4],
            pub bias: [f32; 4],
        }

        const _: () = {
            assert!(size_of::<BackdropCompositeUniform>() == 96);
            assert!(size_of::<BackdropCompositeUniform>() <= SLOT as usize);
        };
        crate::pod::impl_pod_zeroable!(BackdropCompositeUniform {
            place: [f32; 4], r_row: [f32; 4], g_row: [f32; 4], b_row: [f32; 4], a_row: [f32; 4], bias: [f32; 4],
        });

        impl BackdropCompositeUniform {
            #[inline]
            pub fn from_matrix(place: [f32; 4], matrix: rune_core::ColorMatrix) -> Self {
                let m = matrix.to_array();
                Self {
                    place,
                    r_row: [m[0], m[1], m[2], m[3]],
                    g_row: [m[5], m[6], m[7], m[8]],
                    b_row: [m[10], m[11], m[12], m[13]],
                    a_row: [m[15], m[16], m[17], m[18]],
                    bias: [m[4], m[9], m[14], m[19]],
                }
            }

            #[inline]
            pub fn preserves_alpha(&self) -> bool {
                self.a_row == [0.0, 0.0, 0.0, 1.0] && self.bias[3] == 0.0
            }
        }

        pub const FILTER_COMPOSITE_WGSL: &str = "";

        #[inline]
        pub fn filter_composite_wgsl() -> String {
            String::new()
        }

        #[inline]
        pub const fn backdrop_filter_composite_abi_hash() -> u64 {
            0x0d5e_17a3_6d89_4633
        }
    }

    pub struct WarmedBackdropBlur {
        pub format: rune_gpu::TextureFormat,
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Plan {
        pub levels: usize,
        pub share: f32,
        pub region: [f32; 4],
        pub origin: [f32; 2],
        pub size: [u32; 2],
    }

    #[derive(Clone, Copy, Debug)]
    pub enum LayerStep {
        Skip { end: u32 },
        Inline,
        Composite { end: u32, bounds: [f32; 4] },
        Barrier,
    }

    pub fn levels(sigma: f32, top: usize) -> (usize, f32) {
        let top = top.clamp(1, SIGMAS.len() - 1);
        let sigma = sigma.clamp(SIGMAS[0], SIGMAS[top]);
        let n = (1..=top).find(|&n| sigma <= SIGMAS[n]).unwrap_or(top);
        let (a, b) = (SIGMAS[n - 1], SIGMAS[n]);
        (n, ((sigma * sigma - a * a) / (b * b - a * a)).clamp(0.0, 1.0))
    }

    pub fn plan_region(i: &Instance, viewport: (u32, u32)) -> Option<Plan> {
        let sigma = i.params[0];
        if !sigma.is_finite() || !i.rect.iter().all(|v| v.is_finite()) {
            return None;
        }
        let (n, share) = levels(sigma, MIPS as usize - 1);
        let reach = sigma.max(0.0).min(SIGMAS[n]) * 3.0 + 2.0;
        let v = [viewport.0 as f32, viewport.1 as f32];
        let region = [
            (i.rect[0] - reach).max(0.0),
            (i.rect[1] - reach).max(0.0),
            (i.rect[0] + i.rect[2] + reach).min(v[0]),
            (i.rect[1] + i.rect[3] + reach).min(v[1]),
        ];
        if !(region[2] > region[0] && region[3] > region[1]) {
            return None;
        }
        let align = (2u32 << n) as f32;
        let origin = [(region[0] / align).floor() * align, (region[1] / align).floor() * align];
        let size = [0, 1].map(|k| ((((region[k + 2] - origin[k]) / 2.0).ceil() as u32).next_multiple_of(STEP)).max(STEP));
        Some(Plan { levels: n, share, region, origin, size })
    }

    pub fn level_scissor(region: [f32; 4], origin: [f32; 2], pyramid: [u32; 2], m: usize) -> (u32, u32, u32, u32) {
        let k = (2u32 << m) as f32;
        let (w, h) = ((pyramid[0] >> m).max(1), (pyramid[1] >> m).max(1));
        let x = (((region[0] - origin[0]) / k).floor() as u32).saturating_sub(2).min(w - 1);
        let y = (((region[1] - origin[1]) / k).floor() as u32).saturating_sub(2).min(h - 1);
        let r = (((region[2] - origin[0]) / k).ceil() as u32 + 2).min(w);
        let b = (((region[3] - origin[1]) / k).ceil() as u32 + 2).min(h);
        (x, y, r.max(x + 1), b.max(y + 1))
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct BackdropPrefixSig;

    pub struct BackdropBlur {
        pub first: Vec<(rune_gpu::TextureFormat, rune_gpu::BindGroup)>,
        pub prepared_prefix_sig: Option<BackdropPrefixSig>,
        pub white_uploaded: bool,
    }

    impl BackdropBlur {
        #[inline]
        pub fn is_idle(&self) -> bool {
            true
        }

        #[inline]
        pub fn residency_bytes(&self) -> (u64, u32, u64, u64, u32) {
            (0, 0, 0, 0, 0)
        }

        #[inline]
        pub fn gpu_resource_bytes(&self) -> (u64, u32, u64, u32) {
            (0, 0, 0, 0)
        }
    }

    impl Renderer {
        #[doc(hidden)]
        pub fn set_backdrop_filters(&mut self, filters: &[filter::BackdropFilterDraw]) {
            self.layers.pending_backdrop_filters.clear();
            self.layers.pending_backdrop_filters.extend_from_slice(filters);
            if !self.layers.pending_backdrop_filters.is_sorted_by_key(|f| f.instance) {
                self.layers.pending_backdrop_filters.sort_unstable_by_key(|f| f.instance);
            }
        }

        #[inline]
        pub(crate) fn root_blur_occluded(&self, _at: u32, _cull_root_blurs: bool) -> bool {
            false
        }

        #[inline]
        pub fn has_backdrop_blur(&self) -> bool {
            false
        }

        #[inline]
        pub fn has_backdrop_blur_at(&self, _at: u32) -> bool {
            false
        }

        #[inline]
        pub fn is_backdrop_blur_single_batch(&self) -> bool {
            false
        }

        #[inline]
        pub fn backdrop_blur_pyramid_epoch(&self) -> Option<u64> {
            None
        }

        #[inline]
        pub fn has_cached_backdrop_blur(
            &self,
            _at: u32,
            _format: rune_gpu::TextureFormat,
            _expected_epoch: u64,
        ) -> bool {
            false
        }

        #[allow(clippy::too_many_arguments)]
        #[inline]
        pub fn prepare_backdrop_blur(
            &mut self,
            _device: &rune_gpu::Device,
            _queue: &rune_gpu::Queue,
            _instances: &[Instance],
            _viewport: (u32, u32),
            _byte_source: bool,
            _unsubmitted_flush: bool,
            _cull_root_blurs: bool,
        ) {
        }

        #[inline]
        pub fn draw_backdrop_blur(
            &self,
            _pass: &mut ActivePass<'_, '_>,
            _format: rune_gpu::TextureFormat,
            _at: u32,
            _instance: &Instance,
            _target: Option<usize>,
            _cull_end: u32,
        ) {
        }

        #[inline]
        pub(crate) fn root_pass_clear_bits(
            &self,
            _view: &rune_gpu::TextureView,
            _load: &rune_gpu::LoadOp<rune_gpu::Color>,
            _raw_range: &std::ops::Range<u32>,
            _unscaled_viewport: bool,
        ) -> Option<[u64; 4]> {
            None
        }

        #[inline]
        pub(crate) fn whole_pass_cached_blur_epoch(
            &self,
            _view: &rune_gpu::TextureView,
            _format: rune_gpu::TextureFormat,
            _load: &rune_gpu::LoadOp<rune_gpu::Color>,
            _raw_range: &std::ops::Range<u32>,
            _unscaled_viewport: bool,
        ) -> Option<u64> {
            None
        }

        #[inline]
        pub(crate) fn record_backdrop_blur_read(&self, _encoder: &mut rune_gpu::CommandEncoder) {}
    }
}

#[cfg(not(any(feature = "layer-effects", test)))]
pub use stub::{
    BackdropBlur, BackdropPrefixSig, LayerStep, Plan, WarmedBackdropBlur, filter,
    filter::{
        BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw, FILTER_COMPOSITE_WGSL,
        filter_composite_wgsl,
    },
    hooks,
    hooks::register_backdrop_blur,
    level_scissor, levels, plan_region,
};
