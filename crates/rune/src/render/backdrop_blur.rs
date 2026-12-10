//! In-window backdrop blur (`El::backdrop_blur`, `KIND_BACKDROP_BLUR` records). Independent
//! records in the same render pass share a single pass split (`ActivePass::split`), backdrop copy,
//! and packed dual-filter pyramid (one render pass per mip level across the batch, scissored to
//! each tile). Records separated by an overlapping draw stay in distinct splits to preserve exact
//! painter order. Each record composites at its own place inside its rounded rect and clip. The
//! pyramid covers only the active packed batch, grows to fit, shrinks past 4× area hysteresis,
//! and releases after idle frames. Built on the first record; frames without one never touch it.
use bytemuck::{Pod, Zeroable};

use super::*;

mod pipelines;
mod plan;

pub(super) use pipelines::WarmedBackdropBlur;
pub(in crate::render) use plan::{LayerStep, Plan, level_scissor, plan_region};
#[cfg(test)]
pub(super) use plan::{levels, pyramid_target_size, target_capacity};

/// Initial uniform-slot capacity for backdrop blurs in a frame. Frames with more blurred
/// elements grow the buffer so every blurred element blurs, matching CSS `backdrop-filter`.
pub const MAX_BACKDROP_BLURS: usize = 4;

/// Pyramid levels below the backdrop, the first at half resolution.
pub(in crate::render) const MIPS: u32 = 7;
/// Uniform slot stride: the largest `min_uniform_buffer_offset_alignment` WebGPU allows.
const SLOT: u64 = 256;
/// Uniform slots per record: one per level for passes that read the pyramid, then the first
/// down pass, which reads the backdrop.
const SLOTS: usize = MIPS as usize + 1;
/// Pyramid sizes are multiples of this many half-resolution texels, so every level halves
/// exactly and small changes in a region's size don't reallocate.
pub(in crate::render) const STEP: u32 = 1 << (MIPS - 1);
/// Standard deviation in device pixels of the pyramid's blur when its up chain starts at level
/// `n` at full weight (`n = 0`: the half-resolution downsample alone). Measured from the
/// filters' line spread; each level doubles it, and a crossfade mixes variances linearly.
pub(in crate::render) const SIGMAS: [f32; MIPS as usize] = [1.58, 4.53, 9.62, 19.51, 39.15, 78.36, 156.2];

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
pub(in crate::render) fn jimenez_down13(taps: [[f32; 4]; 13]) -> [f32; 4] {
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

/// The down and up passes' shader (`backdrop_blur.wgsl`).
pub(crate) const BLUR_WGSL: &str = super::uber_wgsl::BACKDROP_BLUR;

/// The composite's shader: the clip helpers, then `backdrop_composite.wgsl`.
pub(crate) fn composite_wgsl() -> String { format!("{CLIP_WGSL}\n{}", super::uber_wgsl::BACKDROP_COMPOSITE) }

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Level {
    /// x: share of the coarser level in an up pass.
    pub(super) w: [f32; 4],
    /// The region's bounds in the source's uv, clamping every tap.
    pub(super) region: [f32; 4],
    /// Source uv from target uv: `uv * xy + zw`.
    pub(super) map: [f32; 4],
    /// Where the pyramid sits, in window device pixels: origin xy, extent zw. Level 0 of each
    /// slot carries it for the composite.
    pub(super) place: [f32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<Level>() == 64);
    assert!(std::mem::offset_of!(Level, w) == 0);
    assert!(std::mem::offset_of!(Level, region) == 16);
    assert!(std::mem::offset_of!(Level, map) == 32);
    assert!(std::mem::offset_of!(Level, place) == 48);
};

static NEXT_PYRAMID_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// One record's pyramid run, prepared with its uniforms and batch placement.
#[derive(Clone, Copy)]
struct Record {
    at: u32,
    slot: usize,
    batch: u32,
    /// Index of this record inside `BackdropBlur::batch_members` / `batch_regions`.
    batch_pos: u32,
    /// The up chain starts at this level (at least 1).
    levels: usize,
    /// Blend share of the coarsest level `levels`.
    share: f32,
    /// Window device pixels blurred: the rect plus the blur's reach, inside the viewport.
    region: [f32; 4],
    /// The tile's window origin, aligned to a texel of level `levels` (shifted left/up by
    /// `2 << levels` for interior packed tiles so bilinear taps never cross tile boundaries).
    origin: [f32; 2],
    /// Level-0 offset inside the shared pyramid texture (multiples of `STEP`).
    tile_origin: [u32; 2],
    /// Level-0 dimensions of this tile (positive multiples of `STEP`).
    tile_size: [u32; 2],
    /// Whether this record shares its pyramid with at least one sibling in its batch.
    batched: bool,
}

impl Record {
    fn cache_key(&self) -> plan::CachedRecord {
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

#[derive(Clone, Copy)]
struct Batch {
    /// Exclusive end index inside `BackdropBlur::batch_members` / `batch_regions`.
    end: u32,
}

struct EncodedBatch {
    epoch: u64,
    format: wgpu::TextureFormat,
    in_layer: bool,
    records: Vec<plan::CachedRecord>,
}

struct Pyramid {
    /// Level 0 in texels; level m is `size >> m`.
    size: [u32; 2],
    down: Vec<wgpu::TextureView>,
    up: Vec<wgpu::TextureView>,
    /// The down pass into level m + 1 reads level m.
    down_binds: Vec<wgpu::BindGroup>,
    /// The up pass into level m reads down level m + 1 (where the chain starts) or up level m + 1.
    up_binds: Vec<(wgpu::BindGroup, Option<wgpu::BindGroup>)>,
    /// Up level 0, what the composite samples.
    result: wgpu::BindGroup,
    /// 1x1 opaque white texture bound with `result_layout` so the composite shader emits
    /// `vec4(cov)` when attenuating translucent destinations before adding the blurred sample.
    mask: wgpu::BindGroup,
    /// Exact single-batch contents currently resident in `up[0]` (`None` until encoded).
    encoded: std::sync::Mutex<Option<EncodedBatch>>,
}

pub(super) struct BackdropBlur {
    warmed: WarmedBackdropBlur,
    dummy: wgpu::TextureView,
    white: wgpu::Texture,
    white_view: wgpu::TextureView,
    white_uploaded: bool,
    uniforms: wgpu::Buffer,
    capacity: usize,
    pyramid: Option<Pyramid>,
    /// Releases `pyramid` after `BACKDROP_IDLE_FRAMES` consecutive prepared frames with no blur.
    pyramid_retention: pass::BackdropRetention,
    /// The down pass into level 0, reading the pooled backdrop of each format.
    first: Vec<(wgpu::TextureFormat, wgpu::BindGroup)>,
    records: Vec<Record>,
    batches: Vec<Batch>,
    /// Indices into `records`, grouped contiguously by batch in ascending `at` order.
    batch_members: Vec<u32>,
    /// Window device-pixel blur regions parallel to `batch_members` (for zero-alloc `split` copies).
    batch_regions: Vec<[f32; 4]>,
    inputs: Vec<plan::PreparedInput>,
    surface_positions: Vec<u32>,
    levels: Vec<u8>,
    #[cfg(test)]
    encoded_passes: std::sync::atomic::AtomicU64,
}

impl BackdropBlur {
    pub(super) fn from_warmed(device: &wgpu::Device, warmed: WarmedBackdropBlur) -> Self {
        let dummy = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop blur stand-in"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: warmed.format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }).create_view(&Default::default());
        let white = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop blur mask white"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let white_view = white.create_view(&Default::default());
        let capacity = MAX_BACKDROP_BLURS;
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop blur levels"),
            size: (capacity * SLOTS) as u64 * SLOT,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        BackdropBlur {
            warmed,
            dummy,
            white,
            white_view,
            white_uploaded: false,
            uniforms,
            capacity,
            pyramid: None,
            pyramid_retention: pass::BackdropRetention::Active,
            first: Vec::new(),
            records: Vec::new(),
            batches: Vec::new(),
            batch_members: Vec::new(),
            batch_regions: Vec::new(),
            inputs: Vec::new(),
            surface_positions: Vec::new(),
            levels: Vec::new(),
            #[cfg(test)]
            encoded_passes: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub(super) fn new(device: &wgpu::Device, uber: &wgpu::BindGroupLayout, uber_key: super::pipelines::cache::UberKey, format: wgpu::TextureFormat) -> Self {
        Self::from_warmed(device, WarmedBackdropBlur::new(device, uber, uber_key, format))
    }

    fn levels_binding(&self) -> wgpu::BindingResource<'_> {
        wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &self.uniforms,
            offset: 0,
            size: wgpu::BufferSize::new(std::mem::size_of::<Level>() as u64),
        })
    }

    fn level_bind(&self, device: &wgpu::Device, src: &wgpu::TextureView, fine: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop blur level"),
            layout: &self.warmed.level_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(fine) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.warmed.sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: self.levels_binding() },
            ],
        })
    }

    /// Drops the blur pyramid and its per-frame scratch buffers while leaving live backdrop source
    /// bindings intact.
    pub(super) fn drop_pyramid(&mut self) {
        self.pyramid = None;
        self.pyramid_retention = pass::BackdropRetention::Active;
        self.records = Vec::new();
        self.inputs = Vec::new();
        self.surface_positions = Vec::new();
        self.batches = Vec::new();
        self.batch_members = Vec::new();
        self.batch_regions = Vec::new();
        self.levels = Vec::new();
    }

    /// Drops the cached source bind group for `format` when its pooled backdrop texture is freed,
    /// so `wgpu` does not keep the dropped texture alive through `first`.
    pub(super) fn unbind_backdrop(&mut self, format: wgpu::TextureFormat) {
        self.first.retain(|(f, _)| *f != format);
    }

    #[cfg(test)]
    pub(super) fn has_backdrop_binding(&self, format: wgpu::TextureFormat) -> bool {
        self.first.iter().any(|(f, _)| *f == format)
    }

    #[cfg(test)]
    pub(super) fn pyramid_size(&self) -> Option<[u32; 2]> {
        self.pyramid.as_ref().map(|p| p.size)
    }

    #[cfg(test)]
    pub(super) fn batch_count(&self) -> usize {
        self.batches.len()
    }

    #[cfg(test)]
    pub(super) fn planned_pyramid_passes(&self) -> usize {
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
    pub(super) fn is_idle(&self) -> bool {
        self.records.is_empty() && self.pyramid.is_none()
    }

    /// Drops the pyramid and the bindings of the pooled backdrops, which `Renderer::give_back`
    /// drops; the next blurred frame makes them again.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn give_back(&mut self) {
        self.drop_pyramid();
        self.first.clear();
    }

    /// Returns `(pyramid_bytes, pyramid_allocs, persistent_bytes, persistent_used_bytes, persistent_allocs)`.
    pub(super) fn residency_bytes(&self) -> (u64, u32, u64, u64, u32) {
        let (pyr_bytes, pyr_allocs, stand_ins, uniforms) = self.gpu_parts();
        let uniforms_used = ((self.records.len().saturating_mul(SLOTS)) as u64).saturating_mul(SLOT).min(uniforms);
        (pyr_bytes, pyr_allocs, uniforms.saturating_add(stand_ins), uniforms_used.saturating_add(stand_ins), 3)
    }

    /// Returns `(texture_bytes, texture_count, uniform_buffer_bytes, uniform_buffer_count)`.
    pub(super) fn gpu_resource_bytes(&self) -> (u64, u32, u64, u32) {
        let (pyr_bytes, pyr_allocs, stand_ins, uniforms) = self.gpu_parts();
        (pyr_bytes.saturating_add(stand_ins), pyr_allocs.saturating_add(2), uniforms, 1)
    }

    fn gpu_parts(&self) -> (u64, u32, u64, u64) {
        let bpp = u64::from(self.warmed.format.block_copy_size(None).unwrap_or(4));
        let (pyr_bytes, pyr_allocs) = self.pyramid.as_ref().map_or((0, 0), |p| {
            (super::residency::mip_chain_bytes(p.size[0], p.size[1], p.down.len() as u32, 1, bpp).saturating_mul(2), 2)
        });
        (pyr_bytes, pyr_allocs, super::residency::texture_logical_bytes(&self.white).saturating_add(bpp), self.uniforms.size())
    }

    /// Drops the retained composite `ShaderModule` while keeping compiled composite pipelines.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn drop_shader_module(&mut self) {
        self.warmed.drop_shader_module();
    }

    /// Points the first down pass at the pooled backdrop of `format` (new or resized).
    pub(super) fn bind_backdrop(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, view: &wgpu::TextureView) {
        let bind = self.level_bind(device, view, &self.dummy);
        match self.first.iter_mut().find(|(f, _)| *f == format) {
            Some(slot) => slot.1 = bind,
            None => self.first.push((format, bind)),
        }
    }

    pub(super) fn ensure_composite(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        self.warmed.ensure_composite(device, format);
    }

    /// Grows the level uniform buffer when a frame holds more than `self.capacity` blur records,
    /// rebuilding the bind groups that reference it. Returns the usable slot capacity.
    fn ensure_capacity(&mut self, device: &wgpu::Device, count: usize, backdrops: &[pass::Backdrop]) -> usize {
        let target = plan::target_capacity(self.capacity, count, device.limits().max_buffer_size);
        if target <= self.capacity { return self.capacity; }
        let stride = SLOTS as u64 * SLOT;
        self.uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop blur levels"),
            size: target as u64 * stride,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.capacity = target;
        // Pyramid and backdrop bind groups reference `self.uniforms`; drop the pyramid so
        // `ensure_pyramid` recreates it, and rebind every pooled backdrop against the new buffer.
        self.pyramid = None;
        self.first.clear();
        for bd in backdrops { self.bind_backdrop(device, bd.format, &bd.view); }
        self.capacity
    }

    /// Makes the pyramid's level 0 fit `need` texels (in `STEP`s), shrinking back to `need` when
    /// `have` exceeds four times `need`'s area (matching `Renderer::backdrop_frame`).
    fn ensure_pyramid(&mut self, device: &wgpu::Device, need: [u32; 2], cap: [u32; 2]) {
        let have = self.pyramid.as_ref().map(|p| p.size);
        let size = plan::pyramid_target_size(have, need, cap);
        if have == Some(size) { return; }
        let mips = MIPS;
        let chain = |label| {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: mips,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.warmed.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            (0..mips)
                .map(|m| t.create_view(&wgpu::TextureViewDescriptor { base_mip_level: m, mip_level_count: Some(1), ..Default::default() }))
                .collect::<Vec<_>>()
        };
        let (down, up) = (chain("backdrop blur down"), chain("backdrop blur up"));
        let m = down.len();
        let down_binds = (1..m).map(|k| self.level_bind(device, &down[k - 1], &self.dummy)).collect();
        let up_binds = (0..m.saturating_sub(1))
            .map(|k| (self.level_bind(device, &down[k + 1], &down[k]), (k + 2 < m).then(|| self.level_bind(device, &up[k + 1], &down[k]))))
            .collect();
        let result_bind = |label, view| device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.warmed.result_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.warmed.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: self.levels_binding() },
            ],
        });
        let result = result_bind("backdrop blur result", &up[0]);
        let mask = result_bind("backdrop blur mask", &self.white_view);
        self.pyramid = Some(Pyramid { size, down, up, down_binds, up_binds, result, mask, encoded: std::sync::Mutex::new(None) });
    }

    fn record_matches_pyramid(&self, record: &Record, format: wgpu::TextureFormat, expected_epoch: u64) -> bool {
        if self.batches.len() != 1 { return false; }
        let Some(pyramid) = &self.pyramid else { return false };
        let guard = pyramid.encoded.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_ref() else { return false };
        if enc.in_layer || enc.format != format || enc.epoch != expected_epoch { return false; }
        let key = record.cache_key();
        enc.records.binary_search_by_key(&key.at, |r| r.at).ok().is_some_and(|i| enc.records[i] == key)
    }

    /// Records one down pass and one up pass per mip level across all `members` of a batch,
    /// scissoring each member to its disjoint tile inside the shared pyramid texture.
    fn encode_batch(&self, encoder: &mut wgpu::CommandEncoder, format: wgpu::TextureFormat, in_layer: bool, members: &[u32]) {
        let (Some(pyramid), Some((_, first))) = (&self.pyramid, self.first.iter().find(|(f, _)| *f == format)) else { return };
        let Some(max_n) = members.iter().map(|&idx| self.records[idx as usize].levels).max() else { return };
        fn open_pass<'e>(encoder: &'e mut wgpu::CommandEncoder, dst: &wgpu::TextureView) -> wgpu::RenderPass<'e> {
            encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("backdrop blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst,
                    depth_slice: None,
                    resolve_target: None,
                    // Taps never read past each tile's scissor, so nothing outside needs loading.
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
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
        #[cfg(test)]
        self.encoded_passes.fetch_add(plan::batch_pyramid_passes(max_n) as u64, std::sync::atomic::Ordering::Relaxed);
        let epoch = NEXT_PYRAMID_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let records = members.iter().map(|&idx| self.records[idx as usize].cache_key()).collect();
        *pyramid.encoded.lock().unwrap_or_else(|e| e.into_inner()) = Some(EncodedBatch { epoch, format, in_layer, records });
    }
}

/// Writes the `SLOTS` dynamic uniform entries for `record` into `dst`.
fn write_record_uniforms(dst: &mut [u8], record: &Record, share: f32, pyramid_size: [u32; 2], corner: [f32; 2], held: [f32; 2]) {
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
}

impl Renderer {
    pub(super) fn has_backdrop_blur(&self) -> bool {
        self.backdrop_blur.as_ref().is_some_and(|b| !b.records.is_empty())
    }

    pub(super) fn has_backdrop_blur_at(&self, at: u32) -> bool {
        self.backdrop_blur.as_ref().is_some_and(|b| b.records.binary_search_by_key(&at, |r| r.at).is_ok())
    }

    pub(super) fn is_backdrop_blur_single_batch(&self) -> bool {
        self.backdrop_blur.as_ref().is_some_and(|b| b.batches.len() == 1)
    }

    pub(super) fn backdrop_blur_pyramid_epoch(&self) -> Option<u64> {
        let pyr = self.backdrop_blur.as_ref()?.pyramid.as_ref()?;
        pyr.encoded.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|e| e.epoch)
    }

    pub(super) fn has_cached_backdrop_blur(&self, at: u32, format: wgpu::TextureFormat, expected_epoch: u64) -> bool {
        let Some(blur) = &self.backdrop_blur else { return false };
        let Ok(k) = blur.records.binary_search_by_key(&at, |r| r.at) else { return false };
        blur.record_matches_pyramid(&blur.records[k], format, expected_epoch)
    }

    #[cfg(test)]
    pub(super) fn backdrop_blur_encoded_passes(&self) -> u64 {
        self.backdrop_blur.as_ref().map_or(0, |b| b.encoded_passes.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Builds what this frame's backdrop blur records need, batches independent sibling blurs
    /// within each pass, packs their pyramid tiles, and writes their dynamic uniforms.
    pub(super) fn prepare_backdrop_blur(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        instances: &[Instance],
        (vw, vh): (u32, u32),
    ) {
        if let Some(b) = &mut self.backdrop_blur {
            b.records.clear();
            b.batches.clear();
            b.batch_members.clear();
            b.batch_regions.clear();
        }
        let any = vw > 0
            && vh > 0
            && self.effects.iter().any(|(at, i)| {
                i.kind() == Some(Kind::BackdropBlur)
                    && self.effect_target(*at).is_some()
                    && plan_region(i, (vw, vh)).is_some()
            });
        if !any {
            if let Some(blur) = &mut self.backdrop_blur
                && blur.pyramid.is_some()
                && blur.pyramid_retention.step(pass::BackdropRetentionEvent::Unused)
                    == pass::BackdropRetentionEffect::Release
            {
                blur.drop_pyramid();
            }
            return;
        }
        let mut inputs = self
            .backdrop_blur
            .as_mut()
            .map_or_else(Vec::new, |b| std::mem::take(&mut b.inputs));
        inputs.clear();
        for (at, i) in &self.effects {
            if i.kind() != Some(Kind::BackdropBlur) { continue; }
            let Some((target, _)) = self.effect_target(*at) else { continue };
            let Some(plan) = plan_region(i, (vw, vh)) else { continue };
            let batchable = match target {
                None => true,
                Some(_) => {
                    let (origin, size) = self.target_frame(target);
                    plan::composite_within_viewport(i, origin, size, (vw, vh))
                }
            };
            inputs.push(plan::PreparedInput { at: *at, target, batchable, plan });
        }
        let mut surface_positions = self
            .backdrop_blur
            .as_mut()
            .map_or_else(Vec::new, |b| std::mem::take(&mut b.surface_positions));
        surface_positions.clear();
        if let Some(s) = &self.surfaces {
            surface_positions.extend((0..s.len()).map(|i| s.before_instance(i)));
        }
        let staging = self.uploads.staging(device, queue);
        let layer_fmt = self.layer_format();
        if self.backdrop_blur.is_none() {
            let mut blur = match self.harvest_warmed_backdrop_blur() {
                Some(warmed) if warmed.format == layer_fmt => BackdropBlur::from_warmed(device, warmed),
                _ => BackdropBlur::new(device, &self.bind_layout, self.uber_key, layer_fmt),
            };
            for bd in &self.backdrops { blur.bind_backdrop(device, bd.format, &bd.view); }
            self.backdrop_blur = Some(blur);
        }
        let allow_batching = true;
        let max_tex_dim = device.limits().max_texture_dimension_2d;
        let (max_dim, max_area) = plan::pack_area_limit(vw, vh, max_tex_dim);
        let layers = &self.layers;
        let (corner, held) = self
            .backdrops
            .iter()
            .find(|b| b.format == self.format && b.retention == pass::BackdropRetention::Active)
            .or_else(|| self.backdrops.iter().find(|b| b.retention == pass::BackdropRetention::Active))
            .or_else(|| self.backdrops.first())
            .map_or(([0.0; 2], [vw as f32, vh as f32]), |b| {
                ([b.origin[0] as f32, b.origin[1] as f32], [b.texture.width() as f32, b.texture.height() as f32])
            });
        let Some(blur) = &mut self.backdrop_blur else { return };
        if !blur.white_uploaded {
            staging.write_texture_rect(&blur.white, 0, 0, 1, 1, &[255, 255, 255, 255]);
            blur.white_uploaded = true;
        }
        blur.ensure_composite(device, self.format);
        for (format, _) in &self.extra { blur.ensure_composite(device, *format); }
        if layers.targets.iter().any(Option::is_some) { blur.ensure_composite(device, layer_fmt); }
        let slots = blur.ensure_capacity(device, inputs.len(), &self.backdrops);
        inputs.truncate(slots);
        if inputs.is_empty() {
            blur.inputs = inputs;
            blur.surface_positions = surface_positions;
            return;
        }
        let groups = plan::plan_batches(
            &inputs,
            instances,
            &surface_positions,
            allow_batching,
            max_dim,
            max_area,
            |begin| layers.layer_step_at(begin),
        );
        let mut need = [STEP; 2];
        for g in &groups {
            need[0] = need[0].max(g.total_size[0]);
            need[1] = need[1].max(g.total_size[1]);
        }
        let cap = plan::pyramid_cap(need, max_dim);
        let _retention = blur.pyramid_retention.step(pass::BackdropRetentionEvent::Used);
        blur.ensure_pyramid(device, need, cap);
        let Some(pyramid_size) = blur.pyramid.as_ref().map(|p| p.size) else {
            blur.inputs = inputs;
            blur.surface_positions = surface_positions;
            return;
        };
        blur.records.resize(
            inputs.len(),
            Record {
                at: 0,
                slot: 0,
                batch: 0,
                batch_pos: 0,
                levels: 1,
                share: 0.0,
                region: [0.0; 4],
                origin: [0.0; 2],
                tile_origin: [0; 2],
                tile_size: [STEP; 2],
                batched: false,
            },
        );
        blur.levels.clear();
        blur.levels.resize(inputs.len() * SLOTS * SLOT as usize, 0);
        for (batch_idx, group) in groups.iter().enumerate() {
            let batched = group.members.len() > 1;
            for (&input_idx, &tile) in group.members.iter().zip(&group.tiles) {
                let inp = inputs[input_idx];
                let batch_pos = blur.batch_members.len() as u32;
                blur.batch_members.push(input_idx as u32);
                blur.batch_regions.push(inp.plan.region);
                let rec = Record {
                    at: inp.at,
                    slot: input_idx,
                    batch: batch_idx as u32,
                    batch_pos,
                    levels: inp.plan.levels,
                    share: inp.plan.share,
                    region: inp.plan.region,
                    origin: tile.origin,
                    tile_origin: tile.tile_origin,
                    tile_size: tile.tile_size,
                    batched,
                };
                blur.records[input_idx] = rec;
                write_record_uniforms(&mut blur.levels, &rec, inp.plan.share, pyramid_size, corner, held);
            }
            blur.batches.push(Batch { end: blur.batch_members.len() as u32 });
        }
        blur.inputs = inputs;
        blur.surface_positions = surface_positions;
        staging.write_buffer(&blur.uniforms, 0, &blur.levels);
    }

    /// Draws the backdrop blur record at `at`: if its batch has not been encoded in this pass yet,
    /// splits the pass once to copy and blur the remaining members of its batch, then composites
    /// this record inside its rounded rect and clip. Draws nothing (the element shows only its
    /// fill) when the pass can't be split or the record wasn't prepared.
    pub(super) fn draw_backdrop_blur(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: wgpu::TextureFormat,
        at: u32,
        instance: &Instance,
        target: Option<usize>,
    ) {
        let Some(blur) = &self.backdrop_blur else { return };
        let Ok(k) = blur.records.binary_search_by_key(&at, |r| r.at) else { return };
        let record = &blur.records[k];
        let (Some((_, composite)), Some(pyramid)) = (blur.warmed.composites.iter().find(|(f, _)| *f == format), &blur.pyramid) else { return };
        let (origin, size) = self.target_frame(target);
        let (r, c) = (instance.rect, instance.clip);
        let (rx0, ry0) = (r[0].max(c[0]), r[1].max(c[1]));
        let (rx1, ry1) = ((r[0] + r[2]).min(c[2]), (r[1] + r[3]).min(c[3]));
        if !(rx1 > rx0 && ry1 > ry0) { return; }
        let edge = |v: f32, o: f32, max: u32| (v - o).clamp(0.0, max as f32) as u32;
        let (mut x0, mut y0) = (edge(rx0.floor(), origin[0], size[0]), edge(ry0.floor(), origin[1], size[1]));
        let (mut x1, mut y1) = (edge(rx1.ceil(), origin[0], size[0]), edge(ry1.ceil(), origin[1], size[1]));
        if x1 <= x0 || y1 <= y0 { return; }
        let scope = pass.scissor();
        for [sx, sy, sw, sh] in [scope, pass.bound()].into_iter().flatten() {
            (x0, y0, x1, y1) = (x0.max(sx), y0.max(sy), x1.min(sx + sw), y1.min(sy + sh));
        }
        if x1 <= x0 || y1 <= y0 { return; }
        if let Some(epoch) = pass.cached_blur_epoch() {
            if target.is_some() || !blur.record_matches_pyramid(record, format, epoch) { return; }
        } else if pass.blur_batch() != Some(record.batch) {
            let batch_end = blur.batches[record.batch as usize].end as usize;
            let start = record.batch_pos as usize;
            let members = &blur.batch_members[start..batch_end];
            let regions = &blur.batch_regions[start..batch_end];
            let split = pass.split(self, format, origin, size, target.is_some(), Some(regions), |encoder, backdrop| {
                blur.encode_batch(encoder, backdrop.format, target.is_some(), members);
            });
            if split.is_none() { return; }
            pass.set_blur_batch(Some(record.batch));
        }
        let bind = match target {
            Some(index) => &self.layers.targets[index].as_ref().unwrap().base,
            None => &self.bind_group,
        };
        let offset = [((record.slot * SLOTS) as u64 * SLOT) as u32];
        pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
        pass.set_bind_group(0, bind, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        if target.is_none() && pass.is_opaque() {
            pass.set_pipeline(&composite.source_over);
            pass.set_bind_group(1, &pyramid.result, &offset);
            pass.draw(0..4, at..at + 1);
        } else {
            // Translucent targets (transparent windows, isolated layers, loaded surfaces):
            // SourceOver leaves `(1 - col.a * cov) * dst`, leaking sharp underlying pixels
            // and inflating alpha when `dst.a < 1`. Attenuate destination RGBA by `1 - cov`
            // first, then add premultiplied `col * cov` for exact `mix(dst, col, cov)`.
            pass.set_pipeline(&composite.erase);
            pass.set_bind_group(1, &pyramid.mask, &offset);
            pass.draw(0..4, at..at + 1);
            pass.set_pipeline(&composite.add);
            pass.set_bind_group(1, &pyramid.result, &offset);
            pass.draw(0..4, at..at + 1);
        }
        pass.set_scissor(scope, size);
    }
}

#[cfg(test)]
#[path = "backdrop_blur_tests.rs"]
mod tests;
