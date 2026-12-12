//! Filling atlas masks on the GPU (`text::atlas_fill`): each queued mask is a Windfoil glyph
//! instance drawn into its page, R8, replacing what was there, by the uber shader that draws
//! moving text from outlines, so a mask and its glyph in motion share one coverage function.

use super::*;
use rune_text::QueuedFill;

/// The fill pass's pipeline and what it draws with: the outline store, stand-ins for the atlas
/// and images (a page can't be read while it's drawn into), and one projection uniform + bind
/// group per page height so encoding avoids `copy_buffer_to_buffer` blits.
pub struct FillPass {
    pipeline: wgpu::RenderPipeline,
    /// One 16-byte projection uniform per page height (`ATLAS_START_ROWS` doubling up to `ATLAS_SIZE`).
    projections: Vec<rune_staging::OwnedBuffer>,
    /// Bind group paired with each entry in `projections`.
    binds: Vec<wgpu::BindGroup>,
    instances: rune_staging::GrowBuffer,
}

/// What a fill pass binds besides its own buffers.
pub struct FillBindings<'a> {
    pub layout: &'a wgpu::BindGroupLayout,
    pub globals: &'a wgpu::Buffer,
    pub outlines: &'a wgpu::Texture,
    pub stand_in: &'a wgpu::Texture,
    pub image_sampler: &'a wgpu::Sampler,
}

impl FillPass {
    pub fn build_pipeline(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &dxbc::Shaders) -> wgpu::RenderPipeline {
        let make = |s: &dxbc::Shaders| {
            super::pipelines::fullscreen::fullscreen_pipeline(
                device,
                super::pipelines::fullscreen::FullscreenPipeline::shaders(
                    "atlas fill", layout, s, wgpu::TextureFormat::R8Unorm,
                ).uber(&[Some(metallib::uber_vertex_layout())], metallib::uber_primitive()),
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

    pub fn new(device: &wgpu::Device, layout: &wgpu::PipelineLayout, shader: &dxbc::Shaders, bindings: FillBindings<'_>) -> FillPass {
        let pipeline = Self::build_pipeline(device, layout, shader);
        Self::from_pipeline(device, pipeline, bindings)
    }

    pub fn from_pipeline(device: &wgpu::Device, pipeline: wgpu::RenderPipeline, bindings: FillBindings<'_>) -> FillPass {
        // One projection uniform + bind group per page height a page can have (`ATLAS_START_ROWS`
        // doubling up to `ATLAS_SIZE`): selecting by height avoids `copy_buffer_to_buffer` blits.
        let projections: Vec<rune_staging::OwnedBuffer> = std::iter::successors(Some(ATLAS_START_ROWS), |h| (*h < ATLAS_SIZE).then_some(h * 2))
            .map(|h| {
                let buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("atlas fill projection"),
                    size: 16,
                    usage: wgpu::BufferUsages::UNIFORM,
                    mapped_at_creation: true,
                });
                if let Ok(mut range) = buf.slice(..).get_mapped_range_mut() {
                    let vals = [0.0f32, 0.0, ATLAS_SIZE as f32, h as f32];
                    range.copy_from_slice(bytemuck::cast_slice(&vals));
                }
                buf.unmap();
                rune_staging::OwnedBuffer::from(buf)
            })
            .collect();
        let binds = projections.iter().map(|p| Self::bind(device, &bindings, p)).collect();
        let instances = rune_staging::GrowBuffer::new(
            device,
            "instances",
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            std::mem::size_of::<Instance>(),
            64,
            0,
        );
        FillPass { pipeline, projections, binds, instances }
    }

    pub fn pipeline(&self) -> &wgpu::RenderPipeline {
        &self.pipeline
    }

    fn bind(device: &wgpu::Device, b: &FillBindings<'_>, projection: &wgpu::Buffer) -> wgpu::BindGroup {
        Renderer::bind_group(device, b.layout, b.globals, Some(b.outlines), b.stand_in, b.stand_in, b.image_sampler, Some(projection))
    }

    /// Binds a new outline texture.
    pub fn rebind(&mut self, device: &wgpu::Device, bindings: FillBindings<'_>) {
        self.binds = self.projections.iter().map(|p| Self::bind(device, &bindings, p)).collect();
    }

    /// Logical GPU bytes and counts split into `(projection_uniforms_bytes, count, instance_bytes, count)`.
    pub fn buffer_breakdown(&self) -> (u64, u32, u64, u32) {
        let proj_bytes = self.projections.iter().fold(0u64, |acc, b| acc.saturating_add(b.size()));
        (proj_bytes, self.projections.len() as u32, self.instances.buffer().size(), 1)
    }

    /// Logical GPU bytes and allocation count of this fill pass's uniform and vertex buffers.
    pub fn buffer_residency(&self) -> (u64, u32) {
        let (pb, pc, ib, ic) = self.buffer_breakdown();
        (pb.saturating_add(ib), pc.saturating_add(ic))
    }

    /// Writes the instances of `pages`' fills through `staging`, for [`FillPass::encode`]: the
    /// instance range each page draws.
    fn stage(&mut self, device: &wgpu::Device, staging: &rune_staging::Staging, pages: &[(usize, Vec<QueuedFill>)]) -> Vec<(usize, std::ops::Range<u32>)> {
        let count: usize = pages.iter().map(|(_, f)| f.len()).sum();
        self.instances.ensure(device, count);
        let instances: Vec<Instance> = pages.iter().flat_map(|(_, fills)| fills.iter().map(instance)).collect();
        staging.write_buffer(self.instances.buffer(), 0, bytemuck::cast_slice(&instances));
        let mut first = 0u32;
        pages.iter().map(|(page, fills)| {
            let last = first + fills.len() as u32;
            let range = first..last;
            first = last;
            (*page, range)
        }).collect()
    }

    /// Records the fills `stage` wrote into `encoder`: one pass a page, each drawing into it.
    fn encode(&self, encoder: &mut wgpu::CommandEncoder, pages: &[(&wgpu::Texture, std::ops::Range<u32>)]) {
        for (texture, range) in pages {
            debug_assert!(
                texture.height().is_power_of_two() && (ATLAS_START_ROWS..=ATLAS_SIZE).contains(&texture.height()),
                "atlas page height {} outside expected power-of-two range {ATLAS_START_ROWS}..={ATLAS_SIZE}",
                texture.height(),
            );
            let slot = ((texture.height() / ATLAS_START_ROWS).max(1).ilog2() as usize)
                .min(self.binds.len().saturating_sub(1));
            let view = texture.create_view(&Default::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("atlas fill"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.binds[slot], &[]);
            pass.set_vertex_buffer(0, self.instances.slice(..));
            pass.draw(0..4, range.clone());
        }
    }
}

/// Fills staged by `prepare` and not yet recorded: recorded into the frame's encoder where it
/// first records the renderer's uploads (`flush_uploads`), so a frame that places new glyphs
/// submits once, as any frame does; or submitted on their own ahead of a caller's pass
/// (`submit_uploads`). The device and queue are for that.
pub struct PendingFills {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pages: Vec<(usize, std::ops::Range<u32>)>,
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
pub(crate) const fn backend_atlas_copy_src(backend: wgpu::Backend) -> bool {
    GPU_ATLAS_COPY_ON_SHRINK || matches!(backend, wgpu::Backend::BrowserWebGpu)
}

/// Whether Windfoil atlas pages should carry `COPY_SRC` for GPU-to-CPU readback diagnostics
/// (`Renderer::fill_drift` / `atlas_tests`). Kept off in normal runs so Apple Silicon Metal can
/// allocate the `R8Unorm` glyph atlas in `MTLStorageMode::Shared` for zero-blit uploads.
fn atlas_copy_src() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    {
        true
    }
    #[cfg(all(not(any(test, feature = "test-hooks")), target_arch = "wasm32"))]
    {
        false
    }
    #[cfg(all(not(any(test, feature = "test-hooks")), not(target_arch = "wasm32")))]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("RUNE_FILL_DRIFT").is_some())
    }
}

impl Renderer {
    /// A glyph atlas page; a Windfoil renderer also draws into its pages (`FillPass`).
    /// A glyph atlas page `rows` texels tall (`ATLAS_SIZE` wide): each starts at
    /// `ATLAS_START_ROWS` and grows with what its shelves hold (`prepare`).
    pub fn atlas_texture(device: &wgpu::Device, filled: bool, rows: u32) -> wgpu::Texture {
        let mut extra = if filled { wgpu::TextureUsages::RENDER_ATTACHMENT } else { wgpu::TextureUsages::empty() };
        if backend_atlas_copy_src(device.adapter_info().backend) || (filled && atlas_copy_src()) {
            extra |= wgpu::TextureUsages::COPY_SRC;
        }
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph atlas"),
            size: wgpu::Extent3d { width: ATLAS_SIZE, height: rows, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | extra,
            view_formats: &[],
        })
    }

    /// Records per-page live row counts after glyph uploads so `trim_unused` / `give_back`
    /// can shrink oversized non-Apple pages without disturbing externally populated pages.
    pub(crate) fn sync_atlas_used_rows(&mut self, atlas: &Atlas) {
        self.uploads.atlas_used_rows.clear();
        let used0 = if self.uploads.external_atlas_rows(0) > 0 { self.atlas.height() } else { atlas.page_rows(0) };
        self.uploads.atlas_used_rows.push(used0);
        for index in 0..self.atlas_pages.len() {
            let used = if self.uploads.external_atlas_rows(index + 1) > 0 { self.atlas_pages[index].0.height() } else { atlas.page_rows(index + 1) };
            self.uploads.atlas_used_rows.push(used);
        }
    }

    /// Whether growing glyph atlas `page` can preserve `old`'s already-uploaded texels via a
    /// single GPU-to-GPU `copy_texture_rows` instead of resending every sparse mask or refilling
    /// every settled Windfoil glyph. Requires this renderer's recorded `(epoch, rev)` to match the
    /// page's pre-upload `(epoch, drained_rev)` unconditionally so a second renderer never copies
    /// blank rows for masks drained by another renderer.
    pub(crate) fn can_copy_grown_atlas_page(
        &self,
        atlas: &Atlas,
        page: usize,
        old: &wgpu::Texture,
        staging_lost: bool,
    ) -> bool {
        let epoch = atlas.page_epoch(page);
        let drained = atlas.page_drained_rev(page);
        !staging_lost
            && old.usage().contains(wgpu::TextureUsages::COPY_SRC)
            && self.uploads.external_atlas_rows(page) == 0
            && atlas.page_data(page).is_none_or(<[u8]>::is_empty)
            && !atlas.page_needs_full_resend(page)
            && epoch != 0
            && self.uploads.atlas_page_state(page) == (epoch, drained)
    }

    /// Snapshots each glyph atlas page's pre-upload `(epoch, drained_rev, full_resend)` before
    /// growth, upload, and fill draining so multi-renderer sync advances `atlas_page_epochs` only
    /// when this renderer actually received every revision up to `page_content_rev`.
    pub(crate) fn snapshot_atlas_page_states(atlas: &Atlas) -> [(u64, u64, bool); 8] {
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
        atlas: &Atlas,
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

    /// Non-Apple 4× hysteresis shrink of oversized glyph atlas GPU pages during `trim_unused` /
    /// `give_back`: copies live rows `0..used_rows` GPU-to-GPU via `COPY_SRC` into a smaller
    /// power-of-two page (`ATLAS_START_ROWS..=ATLAS_SIZE`), rebinds, and submits the copy so the
    /// oversized texture drops immediately. Never runs on Apple Silicon (keeping `R8Unorm` pages
    /// off `COPY_SRC` and in `MTLStorageMode::Shared` with zero blits).
    pub(crate) fn shrink_oversized_glyph_atlas(&mut self) -> bool {
        if !GPU_ATLAS_COPY_ON_SHRINK {
            return false;
        }
        let Some(staging) = self.uploads.staging.clone() else { return false };
        let Some(device) = self.live_device_for_trim() else { return false };
        let filled = self.uber.outlines().is_some();
        let mut rebind_page0 = false;
        let mut page_replaced = false;
        let mut copied = false;

        if let Some(&used0) = self.uploads.atlas_used_rows.first() {
            let target0 = used0.next_power_of_two().clamp(ATLAS_PAGE0_START_ROWS, ATLAS_SIZE);
            if self.atlas.height() >= target0.saturating_mul(4)
                && self.atlas.usage().contains(wgpu::TextureUsages::COPY_SRC)
            {
                self.submit_fills();
                let shrunk = rune_staging::OwnedTexture::from(Self::atlas_texture(&device, filled, target0));
                let old = std::mem::replace(&mut self.atlas, shrunk);
                if used0 > 0 {
                    staging.copy_texture_rows(&old, &self.atlas, used0);
                    copied = true;
                }
                rebind_page0 = true;
            }
        }
        for index in 0..self.atlas_pages.len() {
            let Some(&used) = self.uploads.atlas_used_rows.get(index + 1) else { continue };
            let target = used.next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            if self.atlas_pages[index].0.height() >= target.saturating_mul(4)
                && self.atlas_pages[index].0.usage().contains(wgpu::TextureUsages::COPY_SRC)
            {
                self.submit_fills();
                let texture = rune_staging::OwnedTexture::from(Self::atlas_texture(&device, filled, target));
                let bind = Self::bind_group(
                    &device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                let (old, _) = std::mem::replace(&mut self.atlas_pages[index], (texture, bind));
                if used > 0 {
                    staging.copy_texture_rows(&old, &self.atlas_pages[index].0, used);
                    copied = true;
                }
                self.layers.bump_glyph_version(index);
                page_replaced = true;
            }
        }
        if rebind_page0 {
            self.rebind_all(&device);
            self.rebind_spare_targets_for_shrink(&device);
            self.rebind_active_composites(&device);
        }
        if page_replaced {
            self.layers.prune_stale_glyph_bindings();
        }
        if rebind_page0 || page_replaced {
            self.refresh_layer_bindings(&device);
            self.layers.bump_atlas_structural_gen();
            if copied {
                staging.submit();
            }
            return true;
        }
        false
    }

    /// Shrinks an emptied glyph atlas GPU page 0 back to [`ATLAS_START_ROWS`] and drops overflow
    /// pages (`atlas_pages`) with zero `COPY_SRC` blits when `atlas` holds no live masks or
    /// pending fills (such as after `RuntimeCore::release_hidden` on `wasm32` tab hide).
    /// Preserves `uploads.atlas_resets` so the next `prepare` still observes the atlas reset.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    pub fn shrink_empty_glyph_atlas(&mut self, atlas: &Atlas) -> bool {
        if atlas.page_rows(0) != 0 || !atlas.pages.is_empty() || atlas.has_pending_fills() {
            return false;
        }
        let atlas_reset = self.uploads.atlas_resets != atlas.resets();
        // Never erase externally uploaded texels (`atlas_external_rows > 0`) unless `atlas`
        // actually went through a reset (`release_masks` / `release_hidden`).
        if !atlas_reset && self.uploads.atlas_external_rows.iter().any(|&rows| rows > 0) {
            return false;
        }
        let drop_overflow = !self.atlas_pages.is_empty();
        let shrink_page0 = self.atlas.height() > ATLAS_START_ROWS;
        if !drop_overflow && !shrink_page0 {
            return false;
        }
        let Some(device) = self.live_device_for_trim() else {
            return false;
        };
        let filled = self.uber.outlines().is_some();
        self.submit_fills();
        // Always disarm any armed GPU pose before dropping overflow pages or shrinking page 0 so
        // `pose.glyph_binds` can never retain a dropped overflow page texture.
        self.disarm_pose();
        if drop_overflow {
            self.atlas_pages.clear();
            self.uploads.atlas_external_rows.truncate(1);
            self.layers.truncate_glyph_versions(0);
            self.layers.prune_stale_glyph_bindings();
        }
        if shrink_page0 {
            self.atlas = Self::atlas_texture(&device, filled, ATLAS_START_ROWS).into();
            self.uploads.atlas_external_rows.clear();
            self.rebind_all(&device);
            self.rebind_spare_targets_for_shrink(&device);
            self.rebind_active_composites(&device);
        } else if atlas_reset {
            self.uploads.atlas_external_rows.clear();
        }
        self.refresh_layer_bindings(&device);
        self.layers.bump_atlas_structural_gen();
        self.uploads.atlas_used_rows.clear();
        self.uploads.atlas_used_rows.push(0);
        true
    }

    /// Stages the atlas's queued fills (after this frame's row uploads, which they draw over), to
    /// be recorded into the frame's encoder after those uploads (`encode_fills`). Returns `true`
    /// when any fill pass was staged.
    pub fn fill_atlas(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, staging: &rune_staging::Staging, atlas: &mut Atlas) -> bool {
        if !matches!(self.uber, variant::Uber::Windfoil { .. }) { return false; }
        let mut fills = atlas.take_fills();
        if cfg!(debug_assertions) && fill_stats_enabled() && fills.iter().any(|(_, f)| !f.is_empty()) {
            let masks: usize = fills.iter().map(|(_, f)| f.len()).sum();
            let texels: u64 = fills.iter().flat_map(|(_, f)| f.iter().map(|q| u64::from(q.rect[2] * q.rect[3]))).sum();
            eprintln!("rune: fill stats: {masks} masks, {texels} texels this frame");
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
    pub fn encode_fills(&self, encoder: &mut wgpu::CommandEncoder) {
        let Some(pending) = self.fills.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let variant::Uber::Windfoil { fill, .. } = &self.uber else { return };
        let _glyph_atlas = rune_present::timing::stage::StageGuard::enter(rune_present::timing::stage::FrameStage::GlyphAtlas);
        let pages: Vec<(&wgpu::Texture, std::ops::Range<u32>)> = pending.pages.iter().filter_map(|(page, range)| {
            let texture: Option<&wgpu::Texture> = if *page == 0 { Some(&self.atlas) } else { self.atlas_pages.get(page - 1).map(|p| p.0.as_ref()) };
            texture.map(|t| (t, range.clone()))
        }).collect();
        fill.encode(encoder, &pages);
    }

    /// Submits the fills `prepare` staged on their own, the uploads ahead of them, for a draw
    /// into a pass its caller opened (`draw_range`), or a prepare no draw followed.
    pub fn submit_fills(&self) {
        let handles = {
            let fills = self.fills.lock().unwrap_or_else(|e| e.into_inner());
            fills.as_ref().map(|p| (p.device.clone(), p.queue.clone()))
        };
        let Some((device, queue)) = handles else {
            return;
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("atlas fill") });
        self.flush_uploads(&mut encoder);
        queue.submit([encoder.finish()]);
    }
}

/// Whether `RUNE_FILL_STATS` is set, read once per process instead of every frame.
fn fill_stats_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RUNE_FILL_STATS").is_some())
}

/// How far the GPU's atlas fills are from the CPU's (`Renderer::fill_drift`): texels compared,
/// and how many differ by 1, 2, and 3 or more.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FillDrift {
    pub masks: usize,
    pub texels: u64,
    pub off_by: [u64; 3],
    pub max: u8,
}

impl Renderer {
    /// Reads every atlas page back and compares each mask the GPU filled with what
    /// `text::outline::fill_mask` gives for it, byte for byte. A diagnostic: it blocks on the GPU.
    ///
    /// Non-test builds require `RUNE_FILL_DRIFT=1` so Windfoil atlas pages include `COPY_SRC`.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn fill_drift(&self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &rune_text::Atlas) -> FillDrift {
        assert!(
            self.atlas.usage().contains(wgpu::TextureUsages::COPY_SRC),
            "Renderer::fill_drift requires RUNE_FILL_DRIFT=1 (or #[cfg(test)]) so atlas pages include COPY_SRC",
        );
        self.submit_uploads();
        let pages: Vec<&wgpu::Texture> = std::iter::once(self.atlas.as_ref()).chain(self.atlas_pages.iter().map(|(t, _)| t.as_ref())).collect();
        let read = |texture: &wgpu::Texture| -> Vec<u8> {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("fill drift"), size: u64::from(ATLAS_SIZE * ATLAS_SIZE), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let rows = texture.height();
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(texture.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ATLAS_SIZE), rows_per_image: Some(rows) } }, wgpu::Extent3d { width: ATLAS_SIZE, height: rows, depth_or_array_layers: 1 });
            queue.submit([encoder.finish()]);
            // A callback never panics: one that did while a failed wait unwinds (wgpu aborts the map
            // then) would abort the process. A failed map shows as `get_mapped_range`'s error.
            let slice = buffer.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            rune_gpu::health::poll(device, wgpu::PollType::wait_indefinitely()).expect("poll");
            let out = slice.get_mapped_range().expect("mapped").to_vec();
            buffer.unmap();
            out
        };
        let data: Vec<Vec<u8>> = pages.iter().map(|t| read(t)).collect();
        let mut d = FillDrift::default();
        for (page, [x, y, w, h], cpu) in atlas.gpu_fills() {
            let Some(gpu) = data.get(page as usize) else { continue };
            d.masks += 1;
            for row in 0..h {
                for col in 0..w {
                    let g = gpu[((y + row) * ATLAS_SIZE + x + col) as usize];
                    let c = cpu[(row * w + col) as usize];
                    let off = g.abs_diff(c);
                    d.texels += 1;
                    d.max = d.max.max(off);
                    if off > 0 { d.off_by[usize::from(off.min(3)) - 1] += 1; }
                }
            }
        }
        d
    }
}
