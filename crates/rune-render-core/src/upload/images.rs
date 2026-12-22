//! O(changed) image-atlas GPU uploads, O(1) refcounted page pruning, and oversized GPU
//! instance-buffer shrinking.

use rune_image::pixels::ImageAtlas;
use crate::{Instance, Renderer};

const MAX_UPLOAD_INVALIDATE_RECTS: usize = 32;
const MAX_UPLOAD_OVERFLOW_RECTS: usize = 1024;

/// Inline-first accumulator of uploaded shelf texel rectangles for one page (spills to heap
/// beyond 32 rectangles up to 1024 before falling back to whole-page invalidation).
pub(super) struct UploadedRects {
    rects: [[u32; 4]; MAX_UPLOAD_INVALIDATE_RECTS],
    len: usize,
    overflow: Vec<[u32; 4]>,
    full: bool,
    any: bool,
}

impl UploadedRects {
    #[inline]
    pub(super) fn new(full: bool) -> Self {
        Self { rects: [[0; 4]; MAX_UPLOAD_INVALIDATE_RECTS], len: 0, overflow: Vec::new(), full, any: false }
    }

    #[inline]
    pub(super) fn record(&mut self, rect: [u32; 4]) {
        self.any = true;
        if self.full || rect[2] == 0 || rect[3] == 0 {
            return;
        }
        if self.len < MAX_UPLOAD_INVALIDATE_RECTS {
            self.rects[self.len] = rect;
            self.len += 1;
        } else if self.overflow.len() < MAX_UPLOAD_OVERFLOW_RECTS {
            self.overflow.push(rect);
        } else {
            self.overflow.clear();
            self.full = true;
        }
    }

    #[inline]
    pub(super) fn mark_full(&mut self) {
        self.overflow.clear();
        self.full = true;
    }

    #[inline]
    pub(super) fn any(&self) -> bool {
        self.any
    }

    pub(super) fn invalidate_caches(&self, layers: &mut crate::layers_core::LayersCore, page: usize) {
        if self.full {
            layers.invalidate_caches_for_image_page(page);
        } else {
            for &rect in self.rects[..self.len].iter().chain(&self.overflow) {
                layers.invalidate_caches_for_image_rect(page, rect);
            }
        }
    }
}

/// Minimum byte floor when shrinking `Renderer::instances` (256 instances = 32 KiB, matching
/// initial capacity).
const INSTANCE_BUFFER_MIN_BYTES: u64 = 256 * std::mem::size_of::<Instance>() as u64;

impl Renderer {
    /// Uploads changed rectangles and adopts off-thread GPU textures for the runtime's image atlas
    /// in O(changed) time (independent of the total number of tracked images, #6505), then
    /// releases any retained CPU `ImagePage::data` shadow buffers.
    #[inline]
    pub fn upload_images(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, images: &mut ImageAtlas) {
        self.upload_images_inner(device, queue, images, false);
    }

    /// Like [`Self::upload_images`], but keeps CPU `ImagePage::data` buffers while a CPU painter
    /// still shares the atlas (e.g. during Windows CPU-to-GPU handover before commit).
    #[cfg(target_os = "windows")]
    #[inline]
    pub fn upload_images_retaining_cpu(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, images: &mut ImageAtlas) {
        self.upload_images_inner(device, queue, images, true);
    }

    #[inline]
    fn upload_images_inner(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, images: &mut ImageAtlas, retain_cpu: bool) {
        super::hooks::upload_images_dispatch(self, device, queue, images, retain_cpu);
    }

    pub(super) fn upload_images_inner_impl(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, images: &mut ImageAtlas, retain_cpu: bool) {
        crate::upload::drain_pending_head_drops();
        let retain_cpu = retain_cpu || self.uploads.retain_cpu_for_handover;
        self.uploads.pinned_budget_atlases.pin(images.atlas_id());
        #[cfg(not(target_arch = "wasm32"))]
        let uploader_key = crate::upload::worker::for_device(device, self.device_key.as_u64())
            .map(|w| w.device_key());
        #[cfg(target_arch = "wasm32")]
        let uploader_key: Option<u64> = None;
        if images.pages.is_empty() && self.images.is_empty() {
            let mut scratch = std::mem::take(&mut self.uploads.block_images.dirty_scratch);
            images.take_dirty_pages(&mut scratch);
            self.uploads.block_images.dirty_scratch = scratch;
            if !retain_cpu {
                images.set_gpu_device_key(uploader_key);
                images.release_cpu_pages();
            }
            return self.refresh_layer_bindings(device);
        }
        if !retain_cpu {
            images.set_gpu_device_key(uploader_key);
        }
        let staging = self.uploads.staging(device, queue);
        let img_gen_before = self.layers.page_bindings.image_mutation_gen();
        if staging.lost() != self.uploads.lost.1 {
            self.uploads.lost.1 = staging.lost();
            self.images.clear();
            self.uploads.block_images.mip_levels.clear();
            self.uploads.block_images.textures.clear();
            self.uploads.block_images.standalone_textures.clear();
            self.uploads.block_images.owned_head_groups.clear();
            self.uploads.block_images.keys.clear();
            self.uploads.block_images.page_kinds.clear();
            self.uploads.block_images.page_rings.clear();
            self.uploads.block_images.retry_pages.clear();
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            {
                self.uploads.block_images.mipmap_gen = None;
            }
            self.uploads.block_images.needs_full_sync = true;
            self.layers.clear_images();
            self.layers.bump_image_structural_gen_only();
            images.invalidate();
        }

        let atlas_id = images.atlas_id();
        let full_sync_epoch = images.full_sync_epoch();
        let dirty_epoch = images.dirty_epoch();
        let layout_gen = images.layout_gen();
        let old_len = self.images.len();
        let new_len = images.pages.len();

        let atlas_switched = self
            .uploads
            .block_images
            .last_atlas_id
            .is_some_and(|prev| prev != atlas_id)
            || (self.uploads.block_images.last_atlas_id == Some(atlas_id)
                && self.uploads.block_images.last_full_sync_epoch != full_sync_epoch);
        let layout_changed = self.uploads.block_images.last_atlas_id == Some(atlas_id)
            && self.uploads.block_images.last_layout_gen != layout_gen;
        let full_sync = self.uploads.block_images.needs_full_sync
            || self.uploads.block_images.last_atlas_id != Some(atlas_id)
            || self.uploads.block_images.last_full_sync_epoch != full_sync_epoch;

        if rune_gpu::uses_shared_textures(device)
            && (images.has_any_unsealed_frees() || self.has_pending_shelf_free_fences())
        {
            self.poll_shared_shelf_fences(device, images);
        }

        // Fast O(1) steady-state exit when nothing changed since the previous frame.
        if !full_sync
            && !layout_changed
            && old_len == new_len
            && self.uploads.block_images.last_dirty_epoch == dirty_epoch
            && self.uploads.block_images.retry_pages.is_empty()
        {
            if !retain_cpu {
                images.release_cpu_pages();
            }
            return self.refresh_layer_bindings(device);
        }

        if atlas_switched || layout_changed {
            self.layers.bump_image_structural_gen_only();
        }

        let mut dropped_or_replaced = false;
        if new_len < old_len {
            for index in new_len..old_len {
                if self.unbind_image_page(index, images) {
                    self.layers.invalidate_caches_for_image_page(index);
                    self.layers.bump_image_structural_gen_only();
                    self.layers.bump_image_page_content(index);
                    dropped_or_replaced = true;
                }
            }
        }
        super::hooks::sync_image_page_vectors(self, new_len);

        let mut to_visit = std::mem::take(&mut self.uploads.block_images.dirty_scratch);
        to_visit.clear();
        if full_sync {
            images.take_dirty_pages(&mut to_visit);
            to_visit.clear();
            to_visit.extend(0..new_len);
            self.uploads.block_images.retry_pages.clear();
        } else {
            images.take_dirty_pages(&mut to_visit);
            if !self.uploads.block_images.retry_pages.is_empty() {
                to_visit.append(&mut self.uploads.block_images.retry_pages);
            }
            if new_len > old_len {
                to_visit.extend(old_len..new_len);
            }
            if to_visit.len() > 1 {
                rune_core::sort::sort_usize(&mut to_visit);
                to_visit.dedup();
            }
        }

        let mut next_retry = std::mem::take(&mut self.uploads.block_images.retry_pages);
        next_retry.clear();
        let mut shelf_budget = rune_image::pixels::SHELF_UPLOAD_BUDGET_BYTES;
        let mut shelf_deferred_any = false;
        let mut deferred_budgeted = false;
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let mut mipmap_encoder: Option<rune_gpu::CommandEncoder> = None;
        for &index in &to_visit {
            if index >= new_len {
                continue;
            }
            #[cfg(any(test, feature = "test-hooks"))]
            crate::upload::worker::note_upload_page_visited();
            let (active, width, height, block_meta, standalone_meta, tail_meta, shared_tail) = {
                let page = &images.pages[index];
                (
                    page.is_active(),
                    page.width,
                    page.height,
                    page.block_meta(),
                    page.standalone_meta(),
                    page.tail_meta(),
                    page.shared_tail_ref().cloned(),
                )
            };
            // A page past the device's largest texture draws nothing rather than failing validation.
            if !active || width.max(height) > self.max_texture_dim {
                if self.unbind_image_page(index, images) {
                    self.layers.clear_image_version(index);
                    self.layers.invalidate_caches_for_image_page(index);
                    self.layers.bump_image_page_content(index);
                    dropped_or_replaced = true;
                }
                images.clear_page_uploads(index);
                continue;
            }
            let is_new_append = index >= old_len;
            if let Some(meta) = block_meta {
                let retry = super::hooks::upload_block_page_dispatch(
                    self, device, queue, images, index, meta,
                    #[cfg(not(target_arch = "wasm32"))] uploader_key,
                    is_new_append, &mut dropped_or_replaced,
                );
                if retry { next_retry.push(index); }
                continue;
            }
            if let Some(meta) = standalone_meta {
                let retry = self.upload_standalone_page(
                    device,
                    queue,
                    images,
                    index,
                    meta,
                    #[cfg(not(target_arch = "wasm32"))]
                    uploader_key,
                    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
                    &mut mipmap_encoder,
                    is_new_append,
                    &mut dropped_or_replaced,
                );
                if retry {
                    next_retry.push(index);
                }
                continue;
            }
            let foreign_shared_tail = shared_tail.is_some();
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(shared) = shared_tail
                && self.adopt_shared_tail_page(
                    device,
                    images,
                    index,
                    &shared,
                    uploader_key,
                    is_new_append,
                    &mut dropped_or_replaced,
                )
            {
                continue;
            }
            #[cfg(target_arch = "wasm32")]
            let _ = shared_tail;
            if let Some(rune_image::TailPageMeta::Block { format, srgb, .. }) = tail_meta {
                let retry = super::hooks::upload_block_tail_page_dispatch(
                    self, device, queue, images, index, format, srgb, is_new_append, &mut dropped_or_replaced,
                );
                if retry { next_retry.push(index); }
                continue;
            }
            if self.uploads.block_images.keys[index].is_some()
                || self.uploads.block_images.page_kinds[index].is_some()
            {
                dropped_or_replaced |= self.unbind_image_page(index, images);
            }
            let recreated = self.images[index].as_ref().is_none_or(|(t, _)| {
                t.width() != width || t.height() != height || t.format() != rune_gpu::TextureFormat::Rgba8UnormSrgb
            });
            let mut force_full = recreated
                || foreign_shared_tail
                || images.pages[index].needs_upload_retry();
            if recreated {
                self.uploads.block_images.page_rings[index] = None;
                let prev = self.images[index].take();
                dropped_or_replaced |= prev.is_some();
                let is_append_only_grow = prev.as_ref().is_some_and(|(old, _)| {
                    old.width() == width
                        && height > old.height()
                        && old.format() == rune_gpu::TextureFormat::Rgba8UnormSrgb
                }) && images.can_copy_rows_on_grow(index);
                let texture = Self::image_texture(device, width, height);
                if let Some((old, _)) = &prev
                    && is_append_only_grow
                    && (staging.try_copy_texture_rows(old, &texture, old.height())
                        || (rune_gpu::uses_shared_textures(device)
                            && rune_gpu::copy_shared_texture_rect(old, &texture, 0, 0, old.width(), old.height())))
                {
                    #[cfg(any(test, feature = "test-hooks"))]
                    crate::upload::worker::note_gpu_copy();
                    force_full = false;
                }
                let bind = Self::image_bind_group(device, &self.bind_layout, &self.globals, &self.spatial_buf, self.uber.outlines(), &self.atlas, &texture, &self.image_sampler, None);
                self.images[index] = Some((super::ImageSlotTexture::Owned(texture.into()), bind));
                images.retire_all_page_frees(index);
                self.uploads.block_images.mip_levels[index] = 0;
                self.uploads.block_images.keys[index] = None;
                self.uploads.block_images.page_kinds[index] = None;
                if is_new_append || is_append_only_grow {
                    self.layers.bump_image_version_preserving_uvs(index);
                } else {
                    self.layers.bump_image_version(index);
                }
            }
            let mut rects = UploadedRects::new(recreated || force_full);
            let uploaded = if rune_gpu::uses_shared_textures(device) {
                self.upload_shared_shelf_page(
                    device,
                    &staging,
                    images,
                    index,
                    width,
                    height,
                    recreated,
                    force_full,
                    &mut shelf_budget,
                    &mut shelf_deferred_any,
                    &mut deferred_budgeted,
                    &mut dropped_or_replaced,
                    &mut rects,
                )
            } else {
                let texture = &self.images[index].as_ref().unwrap().0;
                let mut wrote = false;
                deferred_budgeted |= images.drain_page_uploads_budgeted(
                    index,
                    force_full,
                    &mut shelf_budget,
                    &mut shelf_deferred_any,
                    |x, y, w, h, bytes| {
                        wrote = true;
                        rects.record([x, y, w, h]);
                        #[cfg(any(test, feature = "test-hooks"))]
                        crate::upload::worker::note_texture_write();
                        staging.write_texture_rect(texture, x, y, w, h, bytes);
                    },
                );
                wrote
            };
            if images.page_needs_upload_retry(index) {
                next_retry.push(index);
            }
            if recreated || uploaded {
                self.layers.sync_uploaded_image_slots(index, images);
                rects.invalidate_caches(&mut self.layers, index);
                self.layers.bump_image_page_content(index);
                if let Some(blur) = &mut self.backdrop_blur {
                    blur.invalidate_prefix_sig();
                }
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        if let Some(encoder) = mipmap_encoder {
            queue.submit([encoder.finish()]);
        }
        to_visit.clear();
        self.uploads.block_images.dirty_scratch = to_visit;
        self.uploads.block_images.retry_pages = next_retry;
        if deferred_budgeted && let Some(wake) = &self.frame_wake {
            wake.notify();
        }
        self.uploads.block_images.last_atlas_id = Some(atlas_id);
        self.uploads.block_images.last_full_sync_epoch = images.full_sync_epoch();
        self.uploads.block_images.last_dirty_epoch = images.dirty_epoch();
        self.uploads.block_images.last_layout_gen = images.layout_gen();
        self.uploads.block_images.needs_full_sync = false;

        if !retain_cpu {
            images.release_cpu_pages();
        }
        if self.layers.page_bindings.image_mutation_gen() != img_gen_before
            && let Some(blur) = &mut self.backdrop_blur
        {
            blur.invalidate_prefix_sig();
        }
        if dropped_or_replaced { self.layers.prune_stale_image_bindings(); }
        self.refresh_layer_bindings(device);
    }

    /// Returns a live `wgpu::Device` handle safe to use during `trim_unused` / `give_back`
    /// (returning `None` when attached host hooks report device loss or terminal failure).
    #[doc(hidden)]
    pub fn live_device_for_trim(&self) -> Option<rune_gpu::Device> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.is_host_lost_or_terminal_failed() {
                return None;
            }
            if let Some(hooks) = &self.host_hooks {
                let mut out = None;
                hooks.with_live_device_for_trim(&mut |device| out = Some(device.clone()));
                return out;
            }
        }
        #[cfg(target_arch = "wasm32")]
        if self.host_hooks.as_ref().is_some_and(|h| h.is_lost()) {
            return None;
        }
        self.uploads.device.clone()
    }

    /// Recreates `self.instances` (plus compact-glyph, flat-shadow, and Windfoil fill buffers)
    /// when oversized past their 4x hysteresis threshold, forgetting the upload baseline, cached
    /// loop units, and any armed retained pose so the next `prepare` repopulates cleanly.
    fn shrink_instance_buffer_if_oversized(&mut self, used_bytes: u64) -> bool {
        let Some(device) = self.live_device_for_trim() else { return false };
        let wide_shrunk = self.instances.shrink_if_oversized(&device, used_bytes, INSTANCE_BUFFER_MIN_BYTES);
        let compact_shrunk = self.shrink_compact_glyphs_if_oversized(&device);
        #[cfg(not(any(feature = "uber-shaders", test)))]
        let flat_shadows_shrunk = self
            .compact_glyphs
            .flat_shadows_slot_mut()
            .and_then(Option::as_mut)
            .is_some_and(|fs| fs.shrink_if_oversized(&device));
        #[cfg(any(feature = "uber-shaders", test))]
        let flat_shadows_shrunk = false;
        let fill_shrunk = crate::outlines::shrink_fill_if_oversized(self, &device);
        if wide_shrunk || compact_shrunk || flat_shadows_shrunk {
            self.forget_instances();
            #[cfg(not(target_arch = "wasm32"))]
            self.clear_damage_loop_units();
        }
        wide_shrunk || compact_shrunk || flat_shadows_shrunk || fill_shrunk
    }

    /// Zeroes drawn instance counts and per-frame batch/effect lists, resets the compact glyph
    /// stream to `Inactive`, and shrinks an oversized GPU instance buffer back to its floor.
    ///
    /// Shared by [`Self::clear_images`] and hidden-window `give_back(true)` under an active GPU
    /// image residency budget (where live `ImageAtlas` textures stay pruned rather than wiped).
    #[doc(hidden)]
    pub fn reset_drawn_frame_buffers_for_give_back(&mut self) -> bool {
        self.count = 0;
        if self.uploads.chunks.take().is_some() { self.uploads.sync_gauge(); }
        self.reset_compact_glyphs_to_inactive();
        crate::outlines::clear_last_fill_instances(self);
        self.image_batches.clear();
        self.effects.clear();
        self.uploads.batched = false;
        self.uploads.first_layer = None;
        self.shrink_instance_buffer_if_oversized(0)
    }

    /// Drops every uploaded image page's GPU texture and any layer bind groups referencing them,
    /// clears drawn instance counts/batches, and shrinks an oversized GPU instance buffer back to
    /// its floor. Returns whether any texture was held. The next `upload_images` recreates
    /// textures/bind groups for pages still present in `ImageAtlas`.
    pub fn clear_images(&mut self) -> bool {
        if !rune_core::render_used::image_used() {
            let shrunk = self.reset_drawn_frame_buffers_for_give_back();
            #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
            if shrunk {
                self.report_pools();
            }
            #[cfg(not(all(feature = "alloc-sites", not(target_arch = "wasm32"))))]
            let _ = shrunk;
            return false;
        }
        let had = self.images.iter().any(Option::is_some);
        let shrunk = self.reset_drawn_frame_buffers_for_give_back();
        let had_slots = !self.images.is_empty()
            || !self.uploads.block_images.textures.is_empty()
            || !self.uploads.block_images.standalone_textures.is_empty()
            || !self.uploads.block_images.owned_head_groups.is_empty()
            || !self.uploads.block_images.page_rings.is_empty();
        if had_slots || had {
            self.images.clear();
            self.uploads.block_images.mip_levels.clear();
            self.uploads.block_images.keys.clear();
            self.uploads.block_images.page_kinds.clear();
            self.uploads.block_images.page_rings.clear();
            self.uploads.block_images.textures.clear();
            self.uploads.block_images.standalone_textures.clear();
            self.uploads.block_images.owned_head_groups.clear();
            self.uploads.block_images.retry_pages.clear();
            self.uploads.block_images.needs_full_sync = true;
            self.layers.clear_images();
            if had { self.layers.bump_image_structural_gen(); }
            if let Some(blur) = &mut self.backdrop_blur {
                blur.invalidate_prefix_sig();
            }
        }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        if had_slots || had || shrunk {
            self.report_pools();
        }
        #[cfg(not(all(feature = "alloc-sites", not(target_arch = "wasm32"))))]
        let _ = shrunk;
        had
    }

    /// Drops GPU textures for image pages `ImageAtlas::rest` or `ImageAtlas::trim_unused`
    /// truncated, emptied, or resized, keeping live pages resident, and shrinks an oversized GPU
    /// instance buffer (4x hysteresis). Releases layer image bind groups only for dropped slots so
    /// unaffected targets stay bound and no freed texture is held. Returns whether any GPU image
    /// texture was dropped.
    #[inline]
    pub fn prune_images(&mut self, images: &ImageAtlas) -> bool {
        // Trim quiet CPU compact-glyph delta shadows independently of live GPU device availability.
        self.trim_compact_glyph_cpu_shadow(Some(rune_core::time::now()));
        let used_bytes = u64::from(self.count).saturating_mul(std::mem::size_of::<Instance>() as u64);
        let shrunk = self.shrink_instance_buffer_if_oversized(used_bytes);
        if !rune_core::render_used::image_used()
            || (self.images.is_empty()
                && self.uploads.block_images.page_rings.is_empty()
                && self.uploads.block_images.textures.is_empty()
                && self.uploads.block_images.standalone_textures.is_empty())
        {
            #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
            if shrunk { self.report_pools(); }
            #[cfg(not(all(feature = "alloc-sites", not(target_arch = "wasm32"))))]
            let _ = shrunk;
            return false;
        }
        super::hooks::prune_images_dispatch(self, images, shrunk)
    }

    pub(super) fn prune_images_pages_impl(&mut self, images: &ImageAtlas, shrunk: bool) -> bool {
        let mut dropped = false;
        let mut changed = self.images.len() > images.pages.len();
        if changed {
            for index in images.pages.len()..self.images.len() {
                dropped |= self.unbind_image_page(index, images);
            }
            self.images.truncate(images.pages.len());
            self.uploads.block_images.mip_levels.truncate(images.pages.len());
            self.uploads.block_images.keys.truncate(images.pages.len());
            self.uploads.block_images.page_kinds.truncate(images.pages.len());
            self.uploads.block_images.page_rings.truncate(images.pages.len());
            self.layers.resize_image_versions(images.pages.len());
        }
        for index in 0..self.images.len() {
            let page = &images.pages[index];
            let mismatch = if let Some(meta) = page.block_meta() {
                !page.is_active()
                    || self.uploads.block_images.keys.get(index).copied().flatten()
                        != Some((meta.source_id, meta.mip_level, meta.generation, meta.gpu_alloc_id))
            } else if let Some(meta) = page.standalone_meta() {
                !page.is_active()
                    || self.uploads.block_images.keys.get(index).copied().flatten()
                        != Some((meta.source_id, meta.mip_level, meta.generation, meta.gpu_alloc_id))
            } else if let Some(shared) = page.shared_tail_ref() {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    !page.is_active()
                        || !shared.is_live()
                        || self.uploads.block_images.page_kinds.get(index).copied().flatten()
                            != Some(crate::upload::compressed::PageTexKind::SharedTail(
                                shared.device_key,
                                shared.tail_page_id,
                            ))
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = shared;
                    !page.is_active()
                }
            } else {
                !page.is_active()
                    || self.uploads.block_images.keys.get(index).copied().flatten().is_some()
                    || self.uploads.block_images.page_kinds.get(index).copied().flatten().is_some()
                    || self.images[index]
                        .as_ref()
                        .is_some_and(|(t, _)| t.width() != page.width || t.height() != page.height)
            };
            if mismatch && self.unbind_image_page(index, images) {
                self.layers.clear_image_version(index);
                dropped = true;
                changed = true;
            }
        }
        if let Some(device) = self.live_device_for_trim() {
            rune_gpu::reap_shared_device(&device);
        }
        for slot in &mut self.uploads.block_images.page_rings {
            if let Some(ring) = slot {
                if ring.trim_idle_spares() {
                    dropped = true;
                }
                if ring.is_empty() {
                    *slot = None;
                }
            }
        }
        let block_before = self.uploads.block_images.textures.len();
        self.uploads.block_images.textures.retain(|_, e| e.ref_count > 0);
        let standalone_before = self.uploads.block_images.standalone_textures.len();
        self.uploads.block_images.standalone_textures.retain(|_, e| e.ref_count > 0);
        if self.uploads.block_images.textures.len() != block_before
            || self.uploads.block_images.standalone_textures.len() != standalone_before
        {
            dropped = true;
        }
        if changed {
            self.uploads.block_images.needs_full_sync = true;
            self.layers.prune_stale_image_bindings();
            self.layers.bump_image_structural_gen();
            if let Some(blur) = &mut self.backdrop_blur {
                blur.invalidate_prefix_sig();
            }
        }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        if changed || dropped || shrunk {
            self.report_pools();
        }
        #[cfg(not(all(feature = "alloc-sites", not(target_arch = "wasm32"))))]
        let _ = shrunk;
        dropped
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_images(&self) -> bool {
        self.images.iter().any(Option::is_some)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn image_texture_count(&self) -> usize {
        let mut count = 0usize;
        self.for_each_unique_image_texture(|_, _| count += 1);
        count
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn image_texture_bytes(&self) -> u64 {
        let mut total = 0u64;
        self.for_each_unique_image_texture(|_, t| {
            total += crate::residency::texture_logical_bytes(t);
        });
        total
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "images_tests.rs"]
pub(super) mod tests;
