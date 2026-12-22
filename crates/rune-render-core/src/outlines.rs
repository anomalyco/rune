//! The outline store's texture (`text::OutlineStore`, binding 4 of the Windfoil shader): its
//! changed rows go up with each frame's uploads, and when the store outgrows it a taller one
//! replaces it and every bind group is made again.

use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use rune_paint::atlas::{OUTLINE_MIN_ROWS, OUTLINE_WIDTH, OutlineBacking, OutlineSupport, is_fill_bench_recording};
use rune_staging::Staging;

use super::*;

/// Lazy `OnceLock` dispatch table for Windfoil outline adoption, outline-store GPU upload,
/// idle outline texture shrinking, and `FillPass` atlas-mask rasterization.
#[allow(clippy::type_complexity)]
pub(crate) struct WindfoilRenderHooks {
    #[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
    pub(crate) adopt_windfoil_for_atlas:
        fn(&mut Renderer, &rune_gpu::Device, &mut dyn GlyphAtlas) -> (bool, bool, bool),
    pub(crate) upload_outlines: fn(&mut Renderer, &rune_gpu::Device, &Staging, &mut dyn GlyphAtlas) -> bool,
    pub(crate) shrink_idle_outlines: fn(&mut Renderer) -> bool,
    pub(crate) fill_atlas:
        fn(&mut Renderer, &rune_gpu::Device, &rune_gpu::Queue, &Staging, &mut dyn GlyphAtlas) -> bool,
    pub(crate) rebind_windfoil_fill: fn(&mut Renderer, &rune_gpu::Device),
    pub(crate) shrink_fill_if_oversized: fn(&mut Renderer, &rune_gpu::Device) -> bool,
    pub(crate) clear_last_fill_instances: fn(&mut Renderer),
}

static WINDFOIL_RENDER_HOOK: OnceLock<WindfoilRenderHooks> = OnceLock::new();

/// Registers the Windfoil outline-rendering and `FillPass` hooks once on first Windfoil use.
#[inline]
pub fn register_windfoil_render() {
    if WINDFOIL_RENDER_HOOK.get().is_some() {
        return;
    }
    register_windfoil_render_cold();
}

#[cold]
#[inline(never)]
fn register_windfoil_render_cold() {
    WINDFOIL_RENDER_HOOK
        .set(WindfoilRenderHooks {
            adopt_windfoil_for_atlas: Renderer::adopt_windfoil_for_atlas_impl,
            upload_outlines: Renderer::upload_outlines_impl,
            shrink_idle_outlines: Renderer::shrink_idle_outlines_impl,
            fill_atlas: Renderer::fill_atlas,
            rebind_windfoil_fill: rebind_windfoil_fill_impl,
            shrink_fill_if_oversized: shrink_fill_if_oversized_impl,
            clear_last_fill_instances: clear_last_fill_instances_impl,
        })
        .ok();
}

#[inline(always)]
pub(crate) fn windfoil_hooks() -> Option<&'static WindfoilRenderHooks> {
    WINDFOIL_RENDER_HOOK.get()
}

/// Test-only inspection of whether `WINDFOIL_RENDER_HOOK` has been registered.
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub fn windfoil_render_registered() -> bool {
    WINDFOIL_RENDER_HOOK.get().is_some()
}

#[inline]
pub(crate) fn fill_atlas_hooked(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    staging: &Staging,
    atlas: &mut dyn GlyphAtlas,
) -> bool {
    if !matches!(renderer.uber, variant::Uber::Windfoil { .. }) {
        return false;
    }
    match windfoil_hooks() {
        Some(h) => (h.fill_atlas)(renderer, device, queue, staging, atlas),
        None => false,
    }
}

#[inline]
pub(crate) fn shrink_fill_if_oversized(renderer: &mut Renderer, device: &rune_gpu::Device) -> bool {
    if !matches!(renderer.uber, variant::Uber::Windfoil { .. }) {
        return false;
    }
    match windfoil_hooks() {
        Some(h) => (h.shrink_fill_if_oversized)(renderer, device),
        None => false,
    }
}

#[inline]
pub(crate) fn clear_last_fill_instances(renderer: &mut Renderer) {
    if !matches!(renderer.uber, variant::Uber::Windfoil { .. }) {
        return;
    }
    if let Some(h) = windfoil_hooks() {
        (h.clear_last_fill_instances)(renderer);
    }
}

fn rebind_windfoil_fill_impl(renderer: &mut Renderer, device: &rune_gpu::Device) {
    if let variant::Uber::Windfoil { outlines, fill, .. } = &mut renderer.uber {
        fill.rebind(
            device,
            fill::FillBindings {
                layout: &renderer.bind_layout,
                globals: &renderer.globals,
                spatial: &renderer.spatial_buf,
                outlines,
                stand_in: &renderer.stand_in,
                image_sampler: &renderer.image_sampler,
            },
        );
    }
}

fn shrink_fill_if_oversized_impl(renderer: &mut Renderer, device: &rune_gpu::Device) -> bool {
    renderer.submit_fills();
    if let variant::Uber::Windfoil { fill, .. } = &mut renderer.uber {
        fill.shrink_if_oversized(device)
    } else {
        false
    }
}

fn clear_last_fill_instances_impl(renderer: &mut Renderer) {
    if let variant::Uber::Windfoil { fill, .. } = &mut renderer.uber {
        fill.clear_last_fill_instances();
    }
}


#[inline]
fn is_oversized_4x(cur_bytes: u64, used_bytes: u64, min_bytes: u64) -> bool {
    cur_bytes > min_bytes
        && used_bytes
            .max(min_bytes)
            .checked_mul(4)
            .is_some_and(|threshold| cur_bytes >= threshold)
}

/// Rows the texture starts with (64 KiB), matching [`OUTLINE_MIN_ROWS`].
pub const MIN_ROWS: u32 = OUTLINE_MIN_ROWS;

/// On non-Apple targets (`DX12`, `Vulkan`, `WebGPU`, `GL`), outline textures already live in
/// GPU-private memory, so enabling `COPY_SRC` lets growth copy existing rows GPU-to-GPU and drop
/// the retained CPU texel shadow (`OutlineBacking::Gpu`). On Apple Silicon native Metal, omitting
/// `COPY_SRC` keeps `outline_texture` in `MTLStorageMode::Shared` for zero-blit `replaceRegion`.
const GPU_OUTLINE_BACKING: bool = !cfg!(target_vendor = "apple");

/// Whether the Windfoil outline texture (`cur_rows` tall) needs growth or shrink for `rows` live
/// outline rows under `max_rows` and `gpu_outline_backing`, preserving Apple CPU-backed 4×
/// hysteresis shrink vs non-Apple GPU-backed idle-deferred shrink identically.
#[inline]
pub(crate) fn outline_resize_needed(
    cur_rows: u32,
    rows: u32,
    max_rows: u32,
    has_full_cpu_texels: bool,
    gpu_outline_backing: bool,
) -> bool {
    if rows > max_rows {
        return false;
    }
    let min_rows = MIN_ROWS.min(max_rows);
    let target_rows = rows.max(min_rows).next_power_of_two().min(max_rows);
    rows > cur_rows
        || (rows == 0 && cur_rows > min_rows)
        || (!gpu_outline_backing
            && cur_rows >= target_rows.saturating_mul(4)
            && has_full_cpu_texels)
}

/// Whether `store` has pending dirty outline texels or requires Windfoil outline texture
/// resize/shrink against `(cur_rows, max_rows, gpu_outline_backing)`.
#[inline]
pub(crate) fn outline_store_needs_upload(
    store: &dyn OutlineSurface,
    cur_rows: u32,
    max_rows: u32,
    gpu_outline_backing: bool,
    staging_lost: bool,
) -> bool {
    let rows = store.rows();
    if outline_resize_needed(
        cur_rows,
        rows,
        max_rows,
        store.has_full_cpu_texels(),
        gpu_outline_backing,
    ) {
        return true;
    }
    if store.backing() == OutlineBacking::Gpu {
        store.has_dirty_texels()
            || store.used_len() > store.gpu_uploaded_texels()
            || store.cpu_texel_bytes() > 0
    } else {
        store.has_dirty_texels() || (staging_lost && store.has_records())
    }
}

impl Renderer {
    /// Whether `store` requires Windfoil adoption, outline texture resize/shrink, or pending
    /// dirty-texel upload on this frame. Steady frames return `false` in O(1) so
    /// `prepare_inner_impl` skips `FrameStage::GlyphAtlas`.
    #[inline]
    pub(crate) fn outlines_need_upload(
        &self,
        store: &dyn OutlineSurface,
        staging_lost: bool,
    ) -> bool {
        let Some(cur_rows) = self.uber.outlines().map(rune_gpu::Texture::height) else {
            return store.has_records()
                && self.uber.support() != OutlineSupport::Unavailable;
        };
        outline_store_needs_upload(
            store,
            cur_rows,
            self.max_texture_dim,
            GPU_OUTLINE_BACKING,
            staging_lost,
        )
    }

    pub fn outline_texture(device: &rune_gpu::Device, rows: u32) -> rune_gpu::Texture {
        let usage = if GPU_OUTLINE_BACKING {
            rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC
        } else {
            rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_DST
        };
        device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("glyph outlines"),
            size: rune_gpu::Extent3d { width: OUTLINE_WIDTH, height: rows, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba32Uint,
            usage,
            view_formats: &[],
        })
    }

    /// Hands text's new outline records to the GPU, growing the texture if they don't fit or
    /// shrinking it when emptied / below `height / 4` (4× hysteresis). Returns `true` when the
    /// outline texture resized or received dirty texels.
    pub fn upload_outlines(&mut self, device: &rune_gpu::Device, staging: &Staging, atlas: &mut dyn GlyphAtlas) -> bool {
        if self.uber.outlines().is_none() {
            return false;
        }
        match windfoil_hooks() {
            Some(h) => (h.upload_outlines)(self, device, staging, atlas),
            None => false,
        }
    }

    fn upload_outlines_impl(&mut self, device: &rune_gpu::Device, staging: &Staging, atlas: &mut dyn GlyphAtlas) -> bool {
        let store = atlas.outlines_mut();
        let max_rows = self.max_texture_dim;
        let Some(cur_rows) = self.uber.outlines().map(rune_gpu::Texture::height) else { return false };
        store.limit_rows(max_rows);
        // Rows past the device's limit start again next frame (`limit_rows`); none go up.
        let rows = store.rows();
        if rows > max_rows { store.clear_dirty(); return false; }
        let min_rows = MIN_ROWS.min(max_rows);
        let target_rows = rows.max(min_rows).next_power_of_two().min(max_rows);
        let needs_resize = outline_resize_needed(
            cur_rows,
            rows,
            max_rows,
            store.has_full_cpu_texels(),
            GPU_OUTLINE_BACKING,
        );
        if !needs_resize
            && !store.has_dirty_texels()
            && (store.backing() == OutlineBacking::Cpu
                || (store.used_len() == store.gpu_uploaded_texels()
                    && store.cpu_texel_bytes() == 0))
        {
            self.uploads.outline_used_rows = rows;
            return false;
        }
        let mut mutated = false;
        if rows > cur_rows {
            self.submit_fills();
            if let variant::Uber::Windfoil { outlines, .. } = &mut self.uber {
                let grown = rune_staging::OwnedTexture::from(Self::outline_texture(device, target_rows));
                let old = std::mem::replace(outlines, grown);
                if store.has_full_cpu_texels() {
                    store.invalidate();
                } else {
                    let copy_rows = store.gpu_uploaded_rows().min(old.height());
                    if copy_rows > 0 {
                        staging.copy_texture_rows(&old, outlines, copy_rows);
                    }
                }
            }
            self.rebind_all(device);
            mutated = true;
        } else if rows == 0 && cur_rows > min_rows {
            // Emptied outline store: shrink straight back to `MIN_ROWS` on all backends with zero `COPY_SRC`.
            self.submit_fills();
            if let variant::Uber::Windfoil { outlines, .. } = &mut self.uber {
                *outlines = Self::outline_texture(device, min_rows).into();
            }
            self.rebind_all(device);
            mutated = true;
        } else if !GPU_OUTLINE_BACKING && cur_rows >= target_rows.saturating_mul(4) && store.has_full_cpu_texels() {
            // Apple / CPU-backed 4× hysteresis shrink: re-upload the smaller prefix via zero-blit
            // `replaceRegion` without adding `COPY_SRC`. Non-Apple GPU-backed stores defer
            // non-empty 4× shrink to `shrink_idle_outlines` on `trim_unused` / `give_back`.
            self.submit_fills();
            if let variant::Uber::Windfoil { outlines, .. } = &mut self.uber {
                *outlines = Self::outline_texture(device, target_rows).into();
                store.invalidate();
            }
            self.rebind_all(device);
            mutated = true;
        }
        self.uploads.outline_used_rows = rows;
        let variant::Uber::Windfoil { outlines, .. } = &self.uber else { return mutated };
        store.drain_dirty_rects(&mut |x, y, w, h, bytes| {
            mutated = true;
            staging.write_texture_rect(outlines, x, y, w, h, bytes);
        });
        mutated
    }

    /// Shrinks an oversized Windfoil GPU outline texture during idle rest (`give_back` /
    /// `trim_unused`) when `OutlineStore::rows()` has dropped to `0` (all backends, zero
    /// `COPY_SRC`) or below `height / 4` (non-Apple `GPU_OUTLINE_BACKING`, copying live rows
    /// `0..used_rows` GPU-to-GPU before rebinding).
    pub(crate) fn shrink_idle_outlines(&mut self) -> bool {
        if self.uber.outlines().is_none() {
            return false;
        }
        match windfoil_hooks() {
            Some(h) => (h.shrink_idle_outlines)(self),
            None => false,
        }
    }

    fn shrink_idle_outlines_impl(&mut self) -> bool {
        let Some(cur_rows) = self.uber.outlines().map(rune_gpu::Texture::height) else {
            return false;
        };
        let max_rows = self.max_texture_dim;
        let min_rows = MIN_ROWS.min(max_rows);
        let used_rows = self.uploads.outline_used_rows;
        let target_rows = used_rows.max(min_rows).next_power_of_two().min(max_rows);
        let shrink_empty = used_rows == 0 && cur_rows > min_rows;
        let shrink_hysteresis = GPU_OUTLINE_BACKING && cur_rows >= target_rows.saturating_mul(4);
        if !shrink_empty && !shrink_hysteresis {
            return false;
        }
        let Some(device) = self.live_device_for_trim() else { return false };
        let new_rows = if shrink_empty { min_rows } else { target_rows };
        let staging = if !shrink_empty && used_rows > 0 {
            let Some(s) = self.uploads.staging.clone() else { return false };
            Some(s)
        } else {
            None
        };
        self.submit_fills();
        let old = if let variant::Uber::Windfoil { outlines, .. } = &mut self.uber {
            let shrunk = rune_staging::OwnedTexture::from(Self::outline_texture(&device, new_rows));
            let old = std::mem::replace(outlines, shrunk);
            if let Some(s) = &staging {
                let copy_rows = used_rows.min(old.height()).min(new_rows);
                if copy_rows > 0 {
                    s.copy_texture_rows(&old, outlines, copy_rows);
                }
            }
            Some(old)
        } else {
            None
        };
        if old.is_some() {
            self.rebind_all(&device);
            self.rebind_spare_targets_for_shrink(&device);
            self.rebind_active_composites(&device);
            self.refresh_layer_bindings(&device);
            self.layers.bump_atlas_structural_gen();
            if let Some(s) = staging {
                s.submit();
            }
            drop(old);
            return true;
        }
        false
    }

    /// Syncs the last-seen outline-store row count before idle trim
    /// (`trim_unused` / `give_back`) so [`Self::shrink_idle_outlines`] immediately reclaims a
    /// settled outline store released during `TextSystem::trim_unused` or `TextSystem::rest`.
    pub fn sync_outline_used_rows(&mut self, rows: u32) {
        self.uploads.outline_used_rows = rows;
    }

    /// Shrinks oversized glyph atlas pages, idle Windfoil outline textures, and 4×-oversized GPU
    /// instance, chunk, compact-glyph, and Windfoil fill buffers during `trim_unused` and
    /// `give_back`, refreshing live layer bindings and releasing stale spare views.
    #[doc(hidden)]
    pub fn shrink_idle_text_textures(&mut self) {
        self.shrink_oversized_glyph_atlas();
        self.shrink_idle_outlines();
        #[cfg(not(target_arch = "wasm32"))]
        self.trim_damage_unused();
        self.shrink_idle_gpu_buffers();
    }

    /// Shrinks 4×-oversized Windfoil fill, wide instance, chunk-arena, and compact-glyph GPU
    /// buffers at rest once no flushed encoder is outstanding.
    ///
    /// Guards each `GrowBuffer::shrink_if_oversized` call behind an explicit `>= 4×` check so
    /// running after `prune_images` inside `trim_unused` / `give_back` never double-ticks
    /// `GrowBuffer`'s 2× cooldown hysteresis.
    fn shrink_idle_gpu_buffers(&mut self) {
        if self.uploads.unsubmitted_flush.load(Ordering::Acquire)
            || self.uploads.outstanding_encoders.load(Ordering::Acquire) > 0
        {
            return;
        }
        let Some(device) = self.live_device_for_trim() else {
            return;
        };
        let fill_oversized = matches!(
            &self.uber,
            variant::Uber::Windfoil { fill, .. }
                if is_oversized_4x(fill.buffer_breakdown().2, 0, fill::FILL_INSTANCE_MIN_BYTES)
        );
        if fill_oversized {
            let _ = shrink_fill_if_oversized(self, &device);
        }

        let was_chunk_active = self.uploads.is_chunk_mode_active();
        let wide_min = (upload::chunks::INITIAL_CHUNK_CAP as u64)
            * std::mem::size_of::<Instance>() as u64;
        let wide_used = if was_chunk_active {
            0
        } else {
            u64::from(self.count).saturating_mul(std::mem::size_of::<Instance>() as u64)
        };
        let wide_shrunk = is_oversized_4x(self.instances.buffer().size(), wide_used, wide_min)
            && self.instances.shrink_if_oversized(&device, wide_used, wide_min);

        let packed_chunk = if was_chunk_active {
            self.uploads
                .chunks
                .as_deref()
                .map_or((0, 0), upload::chunks::ChunkArena::packed_compact_usage)
        } else {
            (0, 0)
        };
        let chunk_shrunk = self
            .uploads
            .chunks
            .as_deref_mut()
            .is_some_and(upload::chunks::ChunkArena::shrink_oversized_gpu_buffer);

        let compact_shrunk =
            self.shrink_idle_compact_glyphs(&device, was_chunk_active, packed_chunk);
        if compact_shrunk && let Some(arena) = self.uploads.chunks.as_deref_mut() {
            arena.invalidate_compact_slots(0);
            arena.deactivate();
        }
        if wide_shrunk || compact_shrunk || (chunk_shrunk && was_chunk_active) {
            if was_chunk_active && !self.uploads.is_chunk_mode_active() {
                self.count = 0;
            }
            self.forget_instances();
            #[cfg(not(target_arch = "wasm32"))]
            self.clear_damage_loop_units();
        }
        if compact_shrunk || chunk_shrunk {
            self.uploads.sync_gauge();
        }
    }

    fn shrink_idle_compact_glyphs(
        &mut self,
        device: &rune_gpu::Device,
        was_chunk_active: bool,
        packed_chunk: (u64, u32),
    ) -> bool {
        let (packed_glyphs, packed_styles) = packed_chunk;
        let chunk_active = self.uploads.is_chunk_mode_active();
        let count = self.count;
        let Some(cg) = self.compact_glyphs.active_mut() else {
            return false;
        };
        let (used_glyphs, used_blocks) = if was_chunk_active {
            if !chunk_active || packed_glyphs == 0 {
                cg.clear_chunk_usage();
            }
            (packed_glyphs, packed_styles)
        } else if cg.has_chunk_usage() {
            // `Uploads::shrink_idle` dropped the emptied `ChunkArena` without calling
            // `forget_compact_glyphs`; release its stale chunk-usage residency counters.
            cg.clear_chunk_usage();
            (0, 0)
        } else if cg.sync.is_synced() {
            (cg.plan.uploaded_glyph_count() as u64, cg.plan.style_blocks)
        } else if count == 0 {
            (0, 0)
        } else {
            // `cg.plan` was cleared (e.g. by `prune_images` calling `forget_instances` after
            // already shrinking against the live plan) while `count > 0` instances remain live.
            // Keep the current allocation instead of collapsing live demand to `0`.
            return false;
        };
        let vb_over = is_oversized_4x(
            cg.vertex_buffer.buffer().size(),
            used_glyphs.saturating_mul(COMPACT_GLYPH_BYTES),
            draw::compact_glyph::COMPACT_GLYPH_BUFFER_MIN_BYTES,
        );
        let sb_over = cg.style_capacity_blocks() > 1
            && used_blocks
                .max(1)
                .checked_mul(4)
                .is_some_and(|threshold| cg.style_capacity_blocks() >= threshold);
        if !vb_over && !sb_over {
            return false;
        }
        // Pass `u64::MAX` (`ShrinkPlan::None`) on a style-only shrink so `vertex_buffer` never
        // shrinks or advances its `2×` cooldown streak; guard `style_buffer` the same way on a
        // vertex-only shrink.
        let shrink_glyphs = if vb_over { used_glyphs } else { u64::MAX };
        let shrink_blocks = if sb_over { used_blocks } else { cg.style_capacity_blocks() };
        let shrunk = cg.shrink_chunk_buffers_if_oversized(device, shrink_glyphs, shrink_blocks);
        if shrunk {
            cg.clear_chunk_usage();
        }
        shrunk
    }

    /// Transitions `OutlineStore` to `OutlineBacking::Gpu` after `fill_atlas` has
    /// finished consuming CPU texels (skipped when `retain_cpu` is set for handover or CPU atlas
    /// fills, or under `RUNE_FILL_RECORD` / `RUNE_FILL_DRIFT`), dropping the CPU shadow to `0 B`.
    pub fn release_cpu_outlines(atlas: &mut dyn GlyphAtlas, retain_cpu: bool) {
        if GPU_OUTLINE_BACKING
            && !retain_cpu
            && !fill::fill_drift_enabled()
            && !is_fill_bench_recording()
            && atlas.outlines().backing() == OutlineBacking::Cpu
            && atlas.outlines().has_records()
        {
            atlas.outlines_mut().set_backing(OutlineBacking::Gpu);
        }
    }

    /// Every bind group again, for a new shader or outline texture.
    pub fn rebind_all(&mut self, device: &rune_gpu::Device) {
        self.uploads.block_images.bind_gen = self.uploads.block_images.bind_gen.wrapping_add(1);
        let outlines = self.uber.outlines();
        self.bind_group = Self::bind_group(device, &self.bind_layout, &self.globals, &self.spatial_buf, outlines, &self.atlas, &self.stand_in, &self.image_sampler, None);
        for page in 0..self.atlas_pages.len() {
            let texture = &self.atlas_pages[page].0;
            let bind = Self::bind_group(device, &self.bind_layout, &self.globals, &self.spatial_buf, outlines, texture, texture, &self.image_sampler, None);
            self.atlas_pages[page].1 = bind;
        }
        for page in 0..self.images.len() {
            let Some((texture, _)) = &self.images[page] else { continue };
            let mip = self.uploads.block_images.mip_levels.get(page).copied().unwrap_or(0);
            let bind = Self::image_bind_group_mip(device, &self.bind_layout, &self.globals, &self.spatial_buf, outlines, &self.atlas, texture, &self.image_sampler, None, mip);
            if let Some(slot) = &mut self.images[page] { slot.1 = bind; }
        }
        self.rebind_layers(device);
        if self.uber.outlines().is_some()
            && let Some(h) = windfoil_hooks()
        {
            (h.rebind_windfoil_fill)(self, device);
        }
    }
}

#[cfg(test)]
#[path = "outlines_tests.rs"]
mod outlines_tests;
