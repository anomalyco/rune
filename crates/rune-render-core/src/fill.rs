//! Filling atlas masks on the GPU (`text::atlas_fill`): each queued mask is a Windfoil glyph
//! instance drawn into its page, R8, replacing what was there, by the uber shader that draws
//! moving text from outlines, so a mask and its glyph in motion share one coverage function.

mod drift;
mod shrink;
pub use drift::FillDrift;
pub(crate) use drift::fill_drift_enabled;

use super::*;
use rune_paint::atlas::QueuedFill;

/// Byte size of one packed `FillPass` `vec4<f32>` projection uniform (`[0, 0, ATLAS_SIZE, h]`).
pub(crate) const FILL_PROJECTION_BYTES: u64 = crate::layers_core::slab_bind::PROJ_BYTES;

/// Floor item capacity when shrinking `FillPass::instances` (`64` instances = `8 KiB`).
pub(crate) const FILL_INSTANCE_FLOOR: usize = 64;

/// Minimum byte floor when shrinking `FillPass::instances` (`64 × 128 B = 8 KiB`).
pub(crate) const FILL_INSTANCE_MIN_BYTES: u64 =
    (FILL_INSTANCE_FLOOR as u64) * std::mem::size_of::<Instance>() as u64;
/// Inline page-range capacity in [`PendingFills`] before spilling to the heap.
const FILL_PAGE_INLINE: usize = 8;
type PendingFillPages = rune_core::SmallBuf<(usize, std::ops::Range<u32>), FILL_PAGE_INLINE>;
type EncodeFillPage<'a> = (usize, &'a rune_gpu::Texture, std::ops::Range<u32>);

/// Number of power-of-two page-height slots packed into `FillPass::projections`
/// (`ATLAS_START_ROWS` doubling up to `ATLAS_SIZE`, i.e. `256/512/1024/2048` = `4`).
#[inline]
pub(crate) const fn fill_projection_slot_count() -> usize {
    let ratio = ATLAS_SIZE / ATLAS_START_ROWS;
    if ratio <= 1 { 1 } else { ratio.ilog2() as usize + 1 }
}

/// Aligned byte stride between consecutive packed `FillPass` projection uniform slots.
#[inline]
pub(crate) const fn fill_projection_stride(min_uniform_align: u32) -> u64 {
    crate::layers_core::slab_bind::align_projection_stride(min_uniform_align)
}

/// Byte offset of `slot` inside the packed `FillPass::projections` uniform buffer.
#[inline]
pub(crate) const fn fill_projection_offset(slot: usize, stride: u64) -> u64 {
    (slot as u64) * stride
}

/// Total byte size of the packed `FillPass::projections` uniform buffer for `min_uniform_align`.
#[inline]
pub(crate) const fn fill_projection_buffer_size(min_uniform_align: u32) -> u64 {
    fill_projection_offset(fill_projection_slot_count(), fill_projection_stride(min_uniform_align))
}

/// Cached `R8Unorm` render-attachment view for one glyph atlas page, paired with the exact
/// `wgpu::Texture` handle so any resize or replacement invalidates cleanly.
struct CachedFillView {
    texture: rune_gpu::Texture,
    view: rune_gpu::TextureView,
}

/// Live GPU resources for [`FillPass`], allocated lazily on the first pending outline fill so
/// renderers that never fill outlines (or before the first outline fill arrives) pay zero fill PSO
/// compilation and zero uniform/vertex buffer VRAM.
struct FillGpu {
    pipeline: rune_gpu::RenderPipeline,
    /// Single packed uniform buffer holding one `16 B` projection per page height
    /// (`ATLAS_START_ROWS` doubling up to `ATLAS_SIZE`) at aligned stride.
    projections: rune_staging::OwnedBuffer,
    /// Aligned byte stride between consecutive slots in `projections`.
    projection_stride: u64,
    /// Number of packed projection slots (`256/512/1024/2048` -> `4`).
    projection_slots: usize,
    /// Bind group paired with each slot in `projections`.
    binds: Vec<rune_gpu::BindGroup>,
    instances: rune_staging::GrowBuffer,
    /// Glyph fill instances staged on the current/latest frame (`0` when idle).
    last_fill_instances: usize,
    /// Cached per-page `R8Unorm` fill target views keyed by page index and texture identity.
    page_views: Vec<Option<CachedFillView>>,
    /// Reusable CPU scratch for packed fill instances, cleared after each staging write.
    stage_scratch: Vec<Instance>,
}

/// The fill pass's pipeline and what it draws with: the outline store, stand-ins for the atlas
/// and images (a page can't be read while it's drawn into), and one packed projection uniform
/// buffer + bind group per page height so encoding avoids `copy_buffer_to_buffer` blits.
///
/// Created lazily via [`FillPass::lazy`] and materialized on first pending outline fill so Frame 1
/// never compiles the `R8Unorm` fill PSO or allocates fill buffers before an outline fill is queued.
pub struct FillPass {
    gpu: Option<FillGpu>,
}

/// What a fill pass binds besides its own buffers.
pub struct FillBindings<'a> {
    pub layout: &'a rune_gpu::BindGroupLayout,
    pub globals: &'a rune_gpu::Buffer,
    pub spatial: &'a rune_gpu::Buffer,
    pub outlines: &'a rune_gpu::Texture,
    pub stand_in: &'a rune_gpu::Texture,
    pub image_sampler: &'a rune_gpu::Sampler,
}

impl FillPass {
    /// Creates an uninitialized lazy fill pass (zero PSO compile, zero GPU buffer allocations).
    pub const fn lazy() -> FillPass {
        FillPass { gpu: None }
    }

    /// Whether the fill PSO and GPU buffers have been materialized.
    #[inline]
    pub fn is_ready(&self) -> bool {
        self.gpu.is_some()
    }

    pub fn build_pipeline(device: &rune_gpu::Device, layout: &rune_gpu::PipelineLayout, shader: &dxbc::Shaders) -> rune_gpu::RenderPipeline {
        let make = |s: &dxbc::Shaders| {
            super::pipelines::fullscreen::fullscreen_pipeline(
                device,
                super::pipelines::fullscreen::FullscreenPipeline::shaders(
                    "atlas fill", layout, s, rune_gpu::TextureFormat::R8Unorm,
                )
                .uber(&[Some(metallib::uber_vertex_layout())], metallib::uber_primitive())
                .uber_cache(),
            )
        };
        // Prefer the Windfoil `Kind::Glyph`-pinned DXBC fragment (`uber.fs-k2.dxbc`) when fresh
        // so atlas fill avoids monolithic `uber.fs` register pressure and PSO compile cost.
        #[cfg(target_os = "windows")]
        if let Some((_, pipeline)) = dxbc::uber_pinned_slot(device, variant::PINNED_SLOT_GLYPH, &make) {
            return pipeline;
        }
        make(shader)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(device: &rune_gpu::Device, layout: &rune_gpu::PipelineLayout, shader: &dxbc::Shaders, bindings: FillBindings<'_>) -> FillPass {
        let pipeline = Self::build_pipeline(device, layout, shader);
        Self::from_pipeline(device, pipeline, bindings)
    }

    pub fn from_pipeline(device: &rune_gpu::Device, pipeline: rune_gpu::RenderPipeline, bindings: FillBindings<'_>) -> FillPass {
        let mut pass = Self::lazy();
        pass.init_from_pipeline(device, pipeline, bindings);
        pass
    }

    pub(crate) fn init_from_pipeline(&mut self, device: &rune_gpu::Device, pipeline: rune_gpu::RenderPipeline, bindings: FillBindings<'_>) {
        // Pack all page-height projections (`ATLAS_START_ROWS` doubling up to `ATLAS_SIZE`) into
        // one uniform buffer at `min_uniform_buffer_offset_alignment` stride: 1 GPU allocation
        // instead of 4, while binding each height at its exact aligned offset with zero blits.
        let heights: Vec<u32> = std::iter::successors(Some(ATLAS_START_ROWS), |h| (*h < ATLAS_SIZE).then_some(h * 2)).collect();
        let min_uniform_align = device.limits().min_uniform_buffer_offset_alignment;
        let projection_stride = fill_projection_stride(min_uniform_align);
        let projection_slots = fill_projection_slot_count();
        debug_assert_eq!(heights.len(), projection_slots);
        let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("atlas fill projections"),
            size: fill_projection_buffer_size(min_uniform_align),
            usage: rune_gpu::BufferUsages::UNIFORM,
            mapped_at_creation: true,
        });
        if let Ok(mut range) = buf.slice(..).get_mapped_range_mut() {
            for (slot, &h) in heights.iter().enumerate() {
                let off = fill_projection_offset(slot, projection_stride) as usize;
                let vals = [0.0f32, 0.0, ATLAS_SIZE as f32, h as f32];
                range.slice(off..off + FILL_PROJECTION_BYTES as usize).copy_from_slice(bytemuck::cast_slice(&vals));
            }
        }
        buf.unmap();
        let projections = rune_staging::OwnedBuffer::from(buf);
        let binds = (0..projection_slots)
            .map(|slot| Self::bind(device, &bindings, &projections, fill_projection_offset(slot, projection_stride)))
            .collect();
        let instances = rune_staging::GrowBuffer::new(
            device,
            "instances",
            rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            std::mem::size_of::<Instance>(),
            FILL_INSTANCE_FLOOR,
            0,
        );
        self.gpu = Some(FillGpu {
            pipeline,
            projections,
            projection_stride,
            projection_slots,
            binds,
            instances,
            last_fill_instances: 0,
            page_views: Vec::new(),
            stage_scratch: Vec::new(),
        });
    }

    fn bind(device: &rune_gpu::Device, b: &FillBindings<'_>, projections: &rune_gpu::Buffer, offset: u64) -> rune_gpu::BindGroup {
        crate::layers_core::slab_bind::bind_group(
            device,
            b.layout,
            b.globals,
            b.spatial,
            Some(b.outlines),
            b.stand_in,
            b.stand_in,
            b.image_sampler,
            Some((projections, offset)),
        )
    }

    /// Binds a new outline texture and drops any cached fill target views.
    pub fn rebind(&mut self, device: &rune_gpu::Device, bindings: FillBindings<'_>) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        gpu.binds = (0..gpu.projection_slots)
            .map(|slot| Self::bind(device, &bindings, &gpu.projections, fill_projection_offset(slot, gpu.projection_stride)))
            .collect();
        gpu.page_views.clear();
    }

    /// Shrinks `FillPass::instances` toward its `64`-instance floor and drops `stage_scratch`.
    /// Callers must flush any staged [`PendingFills`] before calling.
    pub fn shrink_if_oversized(&mut self, device: &rune_gpu::Device) -> bool {
        let Some(gpu) = self.gpu.as_mut() else { return false };
        release_fill_scratch(&mut gpu.stage_scratch);
        let shrunk = gpu.instances.shrink_if_oversized(device, 0, FILL_INSTANCE_MIN_BYTES);
        if shrunk {
            gpu.last_fill_instances = 0;
        }
        shrunk
    }

    /// Marks the fill pass idle (`0` fill instances used on the current frame).
    #[inline]
    pub(crate) fn clear_last_fill_instances(&mut self) {
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.last_fill_instances = 0;
        }
    }

    /// Ensures `page` has a cached `R8Unorm` render-attachment view matching `texture`.
    /// Returns `true` if a new view was created (or replaced after texture resize), `false` on hit.
    pub(crate) fn cache_page_view(&mut self, page: usize, texture: &rune_gpu::Texture) -> bool {
        let Some(gpu) = self.gpu.as_mut() else { return false };
        if gpu.page_views.len() <= page {
            gpu.page_views.resize_with(page + 1, || None);
        }
        if let Some(cached) = &gpu.page_views[page]
            && cached.texture == *texture
        {
            return false;
        }
        gpu.page_views[page] = Some(CachedFillView {
            texture: texture.clone(),
            view: texture.create_view(&Default::default()),
        });
        true
    }

    /// Returns the cached `R8Unorm` view for `page` when it matches `texture`'s exact handle.
    #[inline]
    pub(crate) fn cached_page_view(&self, page: usize, texture: &rune_gpu::Texture) -> Option<&rune_gpu::TextureView> {
        self.gpu
            .as_ref()?
            .page_views
            .get(page)
            .and_then(Option::as_ref)
            .filter(|cached| cached.texture == *texture)
            .map(|cached| &cached.view)
    }

    /// Drops any cached per-page fill views whose atlas texture was resized, replaced, or removed.
    pub(crate) fn invalidate_stale_page_views(
        &mut self,
        page0: &rune_gpu::Texture,
        overflow_pages: &[(rune_staging::OwnedTexture, rune_gpu::BindGroup)],
    ) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        gpu.page_views.truncate(1 + overflow_pages.len());
        if let Some(slot) = gpu.page_views.first_mut()
            && slot.as_ref().is_some_and(|c| c.texture != *page0)
        {
            *slot = None;
        }
        for (i, (tex, _)) in overflow_pages.iter().enumerate() {
            if let Some(slot) = gpu.page_views.get_mut(i + 1)
                && slot.as_ref().is_some_and(|c| c.texture != **tex)
            {
                *slot = None;
            }
        }
    }

    /// Logical GPU bytes and counts split into `(projection_uniforms_bytes, count, instance_bytes, count)`.
    pub fn buffer_breakdown(&self) -> (u64, u32, u64, u32) {
        match &self.gpu {
            Some(gpu) => (gpu.projections.size(), 1, gpu.instances.buffer().size(), 1),
            None => (0, 0, 0, 0),
        }
    }

    /// Logical GPU bytes and allocation count of this fill pass's uniform and vertex buffers.
    pub fn buffer_residency(&self) -> (u64, u32) {
        let (pb, pc, ib, ic) = self.buffer_breakdown();
        (pb.saturating_add(ib), pc.saturating_add(ic))
    }

    /// Logical GPU `(allocated_bytes, used_bytes, allocations)` of this fill pass's buffers.
    /// Reports `0` used bytes when idle (`last_fill_instances == 0`), and counts only the
    /// logical projection payload (`projection_slots × 16 B = 64 B`) rather than alignment padding
    /// when active.
    pub fn buffer_residency_usage(&self) -> (u64, u64, u32) {
        let Some(gpu) = &self.gpu else { return (0, 0, 0) };
        let (pb, pc, ib, ic) = self.buffer_breakdown();
        let alloc = pb.saturating_add(ib);
        let used = if gpu.last_fill_instances == 0 {
            0
        } else {
            let proj_used = (gpu.projection_slots as u64)
                .saturating_mul(FILL_PROJECTION_BYTES)
                .min(pb);
            let inst_used = (gpu.last_fill_instances as u64)
                .saturating_mul(std::mem::size_of::<Instance>() as u64)
                .min(ib);
            proj_used.saturating_add(inst_used).min(alloc)
        };
        (alloc, used, pc.saturating_add(ic))
    }

    #[cfg(test)]
    pub(super) fn instances_mut_for_test(&mut self) -> (&mut rune_staging::GrowBuffer, &mut usize) {
        let gpu = self.gpu.as_mut().expect("FillPass initialized before test access");
        (&mut gpu.instances, &mut gpu.last_fill_instances)
    }

    #[cfg(test)]
    pub(super) fn instances_capacity_for_test(&self) -> usize {
        self.gpu.as_ref().map_or(0, |gpu| gpu.instances.capacity())
    }

    /// Writes the instances of `pages`' fills through `staging`, for [`FillPass::encode`]: the
    /// instance range each non-empty page draws.
    fn stage(&mut self, device: &rune_gpu::Device, staging: &rune_staging::Staging, pages: &[(usize, Vec<QueuedFill>)]) -> PendingFillPages {
        let gpu = self.gpu.as_mut().expect("FillPass initialized before stage");
        let out = pack_fill_instances(&mut gpu.stage_scratch, pages);
        let count = gpu.stage_scratch.len();
        gpu.last_fill_instances = count;
        if count > 0 {
            gpu.instances.ensure(device, count);
            staging.write_buffer(gpu.instances.buffer(), 0, bytemuck::cast_slice(&gpu.stage_scratch));
        }
        clear_and_shrink_fill_scratch(&mut gpu.stage_scratch, count);
        out
    }

    /// Records the fills `stage` wrote into `encoder`: one pass a page, each drawing into it.
    fn encode<'a, P: std::borrow::Borrow<EncodeFillPage<'a>>>(&self, encoder: &mut rune_gpu::CommandEncoder, pages: impl IntoIterator<Item = P>) {
        let Some(gpu) = &self.gpu else { return };
        for entry in pages {
            let (page, texture, range): &EncodeFillPage<'a> = std::borrow::Borrow::borrow(&entry);
            debug_assert!(
                texture.height().is_power_of_two() && (ATLAS_START_ROWS..=ATLAS_SIZE).contains(&texture.height()),
                "atlas page height {} outside expected power-of-two range {ATLAS_START_ROWS}..={ATLAS_SIZE}",
                texture.height(),
            );
            let slot = ((texture.height() / ATLAS_START_ROWS).max(1).ilog2() as usize)
                .min(gpu.binds.len().saturating_sub(1));
            let fallback_view;
            let view = match self.cached_page_view(*page, texture) {
                Some(cached) => cached,
                None => {
                    fallback_view = texture.create_view(&Default::default());
                    &fallback_view
                }
            };
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("atlas fill"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&gpu.pipeline);
            pass.set_bind_group(0, &gpu.binds[slot], &[]);
            pass.set_vertex_buffer(0, gpu.instances.slice(..));
            pass.draw(0..4, range.clone());
        }
    }
}

/// Fills staged by `prepare` and not yet recorded: recorded into the frame's encoder where it
/// first records the renderer's uploads (`flush_uploads`), so a frame that places new glyphs
/// submits once, as any frame does; or submitted on their own ahead of a caller's pass
/// (`submit_uploads`). The device and queue are for that.
pub struct PendingFills {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    pages: PendingFillPages,
}
/// A queued fill as the Windfoil glyph instance that draws it, over its mask and one-texel border
/// (which comes out clear), at zoom 1 with no clip.
fn instance(q: &QueuedFill) -> Instance {
    let [x, y, w, h] = q.rect.map(|v| v as f32);
    let f = q.fill;
    Instance {
        rect: [x - 1.0, y - 1.0, w + 2.0, h + 2.0],
        radii: [x + f.pen[0], y + f.pen[1], f.scale, 1.0],
        fill: [1.0; 4],
        border: [f.record as f32, f.hint as f32, f.radius, f.coverage as f32],
        // A negative exponent marks a fill: the shader rounds the coverage as fill_mask does.
        params: [0.0, KIND_GLYPH, 0.0, -1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn pack_fill_instances(scratch: &mut Vec<Instance>, pages: &[(usize, Vec<QueuedFill>)]) -> PendingFillPages {
    scratch.clear();
    scratch.reserve(pages.iter().map(|(_, fills)| fills.len()).sum());
    let mut out = PendingFillPages::new();
    for (page, fills) in pages {
        if fills.is_empty() { continue; }
        let first = scratch.len() as u32;
        scratch.extend(fills.iter().map(instance));
        out.push((*page, first..scratch.len() as u32));
    }
    out
}

fn clear_and_shrink_fill_scratch(scratch: &mut Vec<Instance>, used: usize) {
    scratch.clear();
    let keep = used.max(FILL_INSTANCE_FLOOR);
    if keep.checked_mul(4).is_some_and(|limit| scratch.capacity() >= limit) { scratch.shrink_to(keep); }
}

fn release_fill_scratch(scratch: &mut Vec<Instance>) {
    if scratch.capacity() > 0 { *scratch = Vec::new(); }
}

/// On native non-Apple targets (`DX12`, `Vulkan`, `GL`), glyph atlas pages live in
/// GPU-private memory, so enabling `COPY_SRC` lets 4× hysteresis shrink copy live rows
/// GPU-to-GPU without CPU re-upload. On Apple Silicon native Metal (keeping `R8Unorm` in
/// `MTLStorageMode::Shared` for zero-blit `replaceRegion`) and `wasm32` (avoiding unnecessary
/// WebGL2 `COPY_SRC`), omit `COPY_SRC` unless tests/`RUNE_FILL_DRIFT` request readback.
pub(crate) const GPU_ATLAS_COPY_ON_SHRINK: bool =
    !cfg!(target_vendor = "apple") && !cfg!(target_arch = "wasm32");

/// Whether `backend` enables `COPY_SRC` on glyph atlas pages so texture growth
/// (`256→512→1024→2048`) copies previously uploaded rows GPU-to-GPU instead of resending
/// every sparse mask through staging / `writeTexture`. Enabled on native non-Apple backends
/// and browser WebGPU; kept off on Apple Metal (`MTLStorageMode::Shared` zero-blit
/// `replaceRegion`) and WebGL2 (`Backend::Gl`).
pub(crate) const fn backend_atlas_copy_src(backend: rune_gpu::Backend) -> bool {
    GPU_ATLAS_COPY_ON_SHRINK || matches!(backend, rune_gpu::Backend::BrowserWebGpu)
}

/// Whether Windfoil atlas pages should carry `COPY_SRC` for GPU-to-CPU readback diagnostics
/// (`Renderer::fill_drift` / `atlas_tests`). Kept off in normal runs so Apple Silicon Metal can
/// allocate the `R8Unorm` glyph atlas in `MTLStorageMode::Shared` for zero-blit uploads.
fn atlas_copy_src() -> bool {
    cfg!(any(test, feature = "test-hooks")) || drift::fill_drift_enabled()
}

impl Renderer {
    /// Whether glyph atlas pages on this renderer include `RENDER_ATTACHMENT` for GPU `FillPass`.
    #[inline]
    pub(crate) fn atlas_needs_render_attachment(&self) -> bool {
        !self.cpu_atlas_fills
            && variant::windfoil_warm::atlas_needs_render_attachment(self.uber.outlines().is_some())
    }

    /// Allocates a glyph atlas page honoring this renderer's CPU-fill and T2T-copy policies.
    #[inline]
    #[doc(hidden)]
    pub fn new_atlas_texture(&self, device: &rune_gpu::Device, rows: u32) -> rune_gpu::Texture {
        Self::atlas_texture_for(device, self.atlas_needs_render_attachment(), self.allow_atlas_t2t_copy, rows)
    }

    /// A glyph atlas page `rows` texels tall (`ATLAS_SIZE` wide): each starts at
    /// `ATLAS_START_ROWS` and grows with what its shelves hold (`prepare`).
    pub fn atlas_texture(device: &rune_gpu::Device, filled: bool, rows: u32) -> rune_gpu::Texture {
        let allow_t2t_copy =
            !rune_gpu::present_policy::dx12_disables_sub4byte_t2t_copy(&device.adapter_info());
        Self::atlas_texture_for(device, filled, allow_t2t_copy, rows)
    }

    /// Like [`Self::atlas_texture`], using an explicit `allow_t2t_copy` gate so legacy Intel DX12
    /// adapters (and policy tests) omit `COPY_SRC` when sub-4-byte T2T copies are disabled.
    pub(crate) fn atlas_texture_for(
        device: &rune_gpu::Device,
        filled: bool,
        allow_t2t_copy: bool,
        rows: u32,
    ) -> rune_gpu::Texture {
        let mut extra = if filled { rune_gpu::TextureUsages::RENDER_ATTACHMENT } else { rune_gpu::TextureUsages::empty() };
        if (allow_t2t_copy && backend_atlas_copy_src(device.adapter_info().backend))
            || (filled && atlas_copy_src())
        {
            extra |= rune_gpu::TextureUsages::COPY_SRC;
        }
        device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("glyph atlas"),
            size: rune_gpu::Extent3d { width: ATLAS_SIZE, height: rows, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::R8Unorm,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST | extra,
            view_formats: &[],
        })
    }

    /// Records per-page live row counts after glyph uploads so `trim_unused` / `give_back`
    /// can shrink oversized non-Apple pages without disturbing externally populated pages.
    pub fn sync_atlas_used_rows(&mut self, atlas: &dyn GlyphAtlas) {
        self.uploads.atlas_used_rows.clear();
        let used0 = if self.uploads.external_atlas_rows(0) > 0 { self.atlas.height() } else { atlas.page_rows(0) };
        self.uploads.atlas_used_rows.push(used0);
        for index in 0..self.atlas_pages.len() {
            let used = if self.uploads.external_atlas_rows(index + 1) > 0 { self.atlas_pages[index].0.height() } else { atlas.page_rows(index + 1) };
            self.uploads.atlas_used_rows.push(used);
        }
        if let variant::Uber::Windfoil { fill, .. } = &mut self.uber {
            fill.clear_last_fill_instances();
            fill.invalidate_stale_page_views(&self.atlas, &self.atlas_pages);
        }
    }

    /// Whether growing glyph atlas `page` can preserve `old`'s already-uploaded texels via a
    /// single GPU-to-GPU `copy_texture_rows` instead of resending every sparse mask or refilling
    /// every settled Windfoil glyph. Requires this renderer's recorded `(epoch, rev)` to match the
    /// page's pre-upload `(epoch, drained_rev)` unconditionally so a second renderer never copies
    /// blank rows for masks drained by another renderer.
    pub(crate) fn can_copy_grown_atlas_page(
        &self,
        atlas: &dyn GlyphAtlas,
        page: usize,
        old: &rune_gpu::Texture,
        staging_lost: bool,
    ) -> bool {
        let epoch = atlas.page_epoch(page);
        let drained = atlas.page_drained_rev(page);
        self.allow_atlas_t2t_copy
            && !staging_lost
            && old.usage().contains(rune_gpu::TextureUsages::COPY_SRC)
            && self.uploads.external_atlas_rows(page) == 0
            && atlas.page_data(page).is_none_or(<[u8]>::is_empty)
            && !atlas.page_needs_full_resend(page)
            && epoch != 0
            && self.uploads.atlas_page_state(page) == (epoch, drained)
    }

    /// Snapshots each glyph atlas page's pre-upload `(epoch, drained_rev, full_resend)` before
    /// growth, upload, and fill draining so multi-renderer sync advances `atlas_page_epochs` only
    /// when this renderer actually received every revision up to `page_content_rev`.
    pub(crate) fn snapshot_atlas_page_states(atlas: &dyn GlyphAtlas) -> [(u64, u64, bool); 8] {
        let mut pre = [(0u64, 0u64, false); 8];
        for (page, slot) in pre.iter_mut().enumerate().take(atlas.page_count()) {
            *slot = (
                atlas.page_epoch(page),
                atlas.page_drained_rev(page),
                atlas.page_needs_full_resend(page),
            );
        }
        pre
    }

    /// Advances this renderer's recorded `(epoch, rev)` per glyph atlas page once pending sparse
    /// uploads and GPU fills have completed. Leaves a page unsynced if another renderer drained
    /// prior revisions that this renderer never uploaded or full-resent.
    pub(crate) fn sync_atlas_page_epochs(
        &mut self,
        atlas: &dyn GlyphAtlas,
        pre_pages: &[(u64, u64, bool); 8],
    ) {
        let total = 1 + self.atlas_pages.len();
        self.uploads.atlas_page_epochs.resize(total, (0, 0));
        for page in 0..total {
            if atlas.page_rows(page) == 0 {
                self.uploads.atlas_page_epochs[page] = (0, 0);
                continue;
            }
            let epoch = atlas.page_epoch(page);
            if atlas.page_needs_upload(page) || atlas.page_has_pending_fills(page) {
                if self.uploads.atlas_page_epochs[page].0 != epoch {
                    self.uploads.atlas_page_epochs[page] = (0, 0);
                }
                continue;
            }
            let rev = atlas.page_content_rev(page);
            let prev = self.uploads.atlas_page_epochs[page];
            let (pre_epoch, pre_drained, did_full_resend) =
                pre_pages.get(page).copied().unwrap_or((0, u64::MAX, false));
            let synced = epoch != 0
                && epoch == pre_epoch
                && (prev == (epoch, pre_drained)
                    || pre_drained == 0
                    || (did_full_resend && !atlas.has_gpu_masks_on_page(page)));
            if synced {
                self.uploads.atlas_page_epochs[page] = (epoch, rev);
            } else if prev.0 != epoch {
                self.uploads.atlas_page_epochs[page] = (0, 0);
            }
        }
    }

    /// Materializes the lazy [`FillPass`] PSO and GPU buffers on the first pending outline fill.
    pub(crate) fn ensure_fill_pass(&mut self, device: &rune_gpu::Device) {
        if matches!(&self.uber, variant::Uber::Windfoil { fill, .. } if fill.is_ready()) {
            return;
        }
        if !matches!(self.uber, variant::Uber::Windfoil { .. }) {
            return;
        }
        use super::pipelines::cache;
        let device_cache = cache::for_device(device);
        let mut compiled = false;
        let cached_or_joined = device_cache.as_ref().and_then(|c| {
            c.get_fill_pipeline(self.uber_key)
                .or_else(|| c.join_fill_pipeline(self.uber_key))
        });
        let fill_pipe = match cached_or_joined {
            Some(p) => p,
            None => {
                if device_cache
                    .as_ref()
                    .is_some_and(|c| c.is_evicted() || c.is_fill_coordinator_shutdown())
                {
                    return;
                }
                compiled = true;
                let p = match &self.shader {
                    Some(s) => FillPass::build_pipeline(device, &self.layout, s),
                    None => {
                        let (s, p) = Self::compile_uber_for_key(device, self.uber_key, |s| {
                            FillPass::build_pipeline(device, &self.layout, s)
                        });
                        if let Some(c) = &device_cache {
                            c.set_uber_shader(self.uber_key, s.clone());
                        }
                        self.shader = Some(s);
                        p
                    }
                };
                if let Some(c) = &device_cache {
                    c.put_fill_pipeline(self.uber_key, p.clone());
                }
                p
            }
        };
        if compiled {
            cache::flush_pipeline_cache_async(device);
        }
        if let variant::Uber::Windfoil { outlines, fill, .. } = &mut self.uber {
            fill.init_from_pipeline(
                device,
                fill_pipe,
                FillBindings {
                    layout: &self.bind_layout,
                    globals: &self.globals,
                    spatial: &self.spatial_buf,
                    outlines,
                    stand_in: &self.stand_in,
                    image_sampler: &self.image_sampler,
                },
            );
        }
    }

    /// Stages the atlas's queued fills (after this frame's row uploads, which they draw over), to
    /// be recorded into the frame's encoder after those uploads (`encode_fills`). Returns `true`
    /// when any fill pass was staged, or `false` (leaving queued fills pending on `atlas`) when
    /// the lazy [`FillPass`] cannot be initialized yet.
    pub fn fill_atlas(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, staging: &rune_staging::Staging, atlas: &mut dyn GlyphAtlas) -> bool {
        if self.cpu_atlas_fills
            || !matches!(self.uber, variant::Uber::Windfoil { .. })
            || !atlas.has_pending_fills()
        {
            return false;
        }
        // Materialize and verify `FillPass` before `take_fills()` drains `atlas.fills` and
        // transitions queued glyphs from `Residency::Pending` to `Residency::Filled`.
        self.ensure_fill_pass(device);
        if !matches!(&self.uber, variant::Uber::Windfoil { fill, .. } if fill.is_ready()) {
            return false;
        }
        let mut fills = atlas.take_fills();
        if cfg!(debug_assertions) && drift::fill_stats_enabled() && fills.iter().any(|(_, f)| !f.is_empty()) {
            let masks: usize = fills.iter().map(|(_, f)| f.len()).sum();
            let texels: u64 = fills.iter().flat_map(|(_, f)| f.iter().map(|q| u64::from(q.rect[2] * q.rect[3]))).sum();
            rune_core::eprintln_lossy!("rune: fill stats: {masks} masks, {texels} texels this frame");
        }
        let max_page = self.atlas_pages.len();
        fills.retain(|(page, f)| !f.is_empty() && *page <= max_page);
        if fills.is_empty() {
            return false;
        }
        // A prepare whose fills no draw recorded: they go now, before their instances are
        // written over.
        self.submit_fills();
        let variant::Uber::Windfoil { fill, .. } = &mut self.uber else { return false };
        for (page, _) in &fills {
            let texture: Option<&rune_gpu::Texture> = if *page == 0 {
                Some(&self.atlas)
            } else {
                self.atlas_pages.get(page - 1).map(|p| p.0.as_ref())
            };
            if let Some(texture) = texture {
                fill.cache_page_view(*page, texture);
            }
        }
        let pages = fill.stage(device, staging, &fills);
        let pending = PendingFills {
            device: device.clone(),
            queue: queue.clone(),
            pages,
        };
        // Swap under the lock; the replaced fills (device, queue, page ranges) drop after it.
        let replaced = self
            .fills
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(pending);
        drop(replaced);
        true
    }

    /// Records the fills `prepare` staged into `encoder`, after the uploads already recorded there.
    pub fn encode_fills(&self, encoder: &mut rune_gpu::CommandEncoder) {
        let Some(pending) = self.fills.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let variant::Uber::Windfoil { fill, .. } = &self.uber else { return };
        rune_staging::track_encoder(encoder);
        let _glyph_atlas = rune_present::timing::stage::StageGuard::enter(rune_present::timing::stage::FrameStage::GlyphAtlas);
        let pages = pending.pages.into_iter().filter_map(|(page, range)| {
            let texture: Option<&rune_gpu::Texture> = if page == 0 { Some(&self.atlas) } else { self.atlas_pages.get(page - 1).map(|p| p.0.as_ref()) };
            texture.map(|t| (page, t, range))
        });
        fill.encode(encoder, pages);
    }

    /// Returns cloned `(device, queue)` handles for pending staged fills, if any.
    pub(crate) fn pending_fill_handles(&self) -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
        let fills = self.fills.lock().unwrap_or_else(|e| e.into_inner());
        fills.as_ref().map(|p| (p.device.clone(), p.queue.clone()))
    }

    /// Submits staged fills (and the uploads ahead of them) on a dedicated encoder without
    /// synchronizing `unsubmitted_flush` or globals fallback tracking. Called only by
    /// [`Self::submit_pending_fills_synchronized`].
    pub(crate) fn submit_fills_raw(&self, device: &rune_gpu::Device, queue: &rune_gpu::Queue) {
        let mut encoder = self.track_command_encoder(
            device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: Some("atlas fill") }),
        );
        self.flush_uploads(encoder.encoder_mut());
        encoder.submit_on(queue);
    }

    /// Submits the fills `prepare` staged on their own, the uploads ahead of them, for a draw
    /// into a pass its caller opened (`draw_range`), or a prepare no draw followed.
    ///
    /// Delegates through `submit_pending_fills_synchronized` so `unsubmitted_flush` and staged
    /// globals fallback tracking stay synchronized across every caller.
    pub fn submit_fills(&self) {
        let _ = self.submit_pending_fills_synchronized();
    }
}

#[cfg(test)]
#[path = "fill_tests.rs"]
mod fill_tests;
#[cfg(test)]
#[path = "fill_fast_tests.rs"]
mod fill_fast_tests;
