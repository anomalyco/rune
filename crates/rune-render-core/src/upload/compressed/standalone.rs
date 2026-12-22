//! Standalone multi-mip RGBA8 page adoption and synchronous fallback upload for [`Renderer`].

use rune_image::StandalonePageMeta;
use rune_image::pixels::ImageAtlas;

use super::{BlockGpuTexture, ImageSlotTexture, PageTexKind, mip_covers, shared_map, shared_map_mut};
use crate::Renderer;
use crate::upload::head_control::{
    ManagedHeadTexture, checked_rgba_write_layout, max_mip_level_count,
};

impl Renderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_shared_standalone_entry(
        &mut self,
        device: &rune_gpu::Device,
        images: &ImageAtlas,
        current_page: usize,
        source_id: u64,
        mip_level: u32,
        texture: rune_gpu::Texture,
        generation: u64,
        alloc_id: u64,
        format: rune_gpu::TextureFormat,
        base_mip: u32,
        mip_count: u32,
        prefer_new: bool,
        dropped_or_replaced: &mut bool,
    ) -> Option<(rune_gpu::Texture, u32, bool)> {
        self.ensure_shared_entry(
            device,
            images,
            current_page,
            PageTexKind::Standalone,
            source_id,
            mip_level,
            texture,
            generation,
            alloc_id,
            format,
            base_mip,
            mip_count,
            prefer_new,
            dropped_or_replaced,
        )
    }

    /// Ensures the shared multi-mip entry for `(kind, source_id)` covers `mip_level`.
    ///
    /// When an existing live covering texture shares `(generation, alloc_id, format)`, it is kept
    /// unless `prefer_new` is set for a differing covering handle (adopting a worker-resident
    /// texture already pinned in `GpuResidentSlot` so native VRAM never holds both copies).
    /// Rejects unbindable or overflowing mip ranges before insertion, unbinds stale/out-of-range
    /// sibling slots against the old entry, migrates in-range siblings onto the replacement, and
    /// inserts the replacement with `ref_count == migrated` before dropping the old entry. Returns
    /// `(texture, view_mip, current_page_was_unbound)` on success.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_shared_entry(
        &mut self,
        device: &rune_gpu::Device,
        images: &ImageAtlas,
        current_page: usize,
        kind: PageTexKind,
        source_id: u64,
        mip_level: u32,
        texture: rune_gpu::Texture,
        generation: u64,
        alloc_id: u64,
        format: rune_gpu::TextureFormat,
        base_mip: u32,
        mip_count: u32,
        prefer_new: bool,
        dropped_or_replaced: &mut bool,
    ) -> Option<(rune_gpu::Texture, u32, bool)> {
        let existing_same_identity = if let Some(existing) =
            shared_map(&self.uploads.block_images, kind).get(&source_id)
        {
            let same_identity = existing.generation == generation
                && existing.alloc_id == alloc_id
                && existing.format == format;
            let covers_existing = base_mip <= existing.base_mip
                && base_mip
                    .checked_add(mip_count)
                    .zip(existing.base_mip.checked_add(existing.mip_count))
                    .is_some_and(|(new_end, old_end)| new_end >= old_end);
            let adopt_resident = prefer_new
                && existing.texture.as_ref() != &texture
                && mip_covers(base_mip, mip_count, mip_level)
                && covers_existing;
            if same_identity
                && !adopt_resident
                && mip_covers(existing.base_mip, existing.mip_count, mip_level)
                && (existing.ref_count > 0
                    || (existing.base_mip == base_mip
                        && existing.mip_count == mip_count
                        && existing.texture.as_ref() == &texture))
            {
                let keep = existing.texture.clone_handle();
                let view_mip = mip_level - existing.base_mip;
                #[cfg(target_arch = "wasm32")]
                if keep != texture {
                    drop(rune_staging::OwnedTexture::new(texture));
                }
                return Some((keep, view_mip, false));
            }
            Some(same_identity)
        } else {
            None
        };

        if !mip_covers(base_mip, mip_count, mip_level) {
            #[cfg(target_arch = "wasm32")]
            if shared_map(&self.uploads.block_images, kind)
                .get(&source_id)
                .is_none_or(|e| e.texture.as_ref() != &texture)
            {
                drop(rune_staging::OwnedTexture::new(texture));
            }
            return None;
        }

        let new_tex = texture.clone();
        let mut current_replaced = false;
        let mut to_migrate: Vec<(usize, u32)> = Vec::new();
        if let Some(same_identity) = existing_same_identity {
            let mut to_unbind: Vec<usize> = Vec::new();
            let slot_count = self
                .images
                .len()
                .min(self.uploads.block_images.page_kinds.len())
                .min(self.uploads.block_images.keys.len())
                .min(self.uploads.block_images.mip_levels.len());
            for j in 0..slot_count {
                if self.uploads.block_images.page_kinds[j] == Some(kind)
                    && let Some((sid, slot_mip, slot_gen, slot_alloc)) =
                        self.uploads.block_images.keys[j]
                    && sid == source_id
                {
                    if j != current_page
                        && same_identity
                        && slot_gen == generation
                        && slot_alloc == alloc_id
                        && self.images[j].is_some()
                        && mip_covers(base_mip, mip_count, slot_mip)
                    {
                        to_migrate.push((j, slot_mip - base_mip));
                    } else {
                        to_unbind.push(j);
                    }
                }
            }
            // Unbind stale siblings (and `current_page` itself) against the old entry first so
            // `unbind_image_page` never decrements the replacement entry.
            for j in to_unbind {
                if self.unbind_image_page(j, images) {
                    *dropped_or_replaced = true;
                    if j == current_page {
                        current_replaced = true;
                    } else {
                        self.layers.clear_image_version(j);
                        self.layers.invalidate_caches_for_image_page(j);
                        self.layers.bump_image_page_content(j);
                    }
                }
            }
        }

        let mut migrated = 0u32;
        for (j, sib_view_mip) in to_migrate {
            let bind = Self::image_bind_group_mip(
                device,
                &self.bind_layout,
                &self.globals,
                &self.spatial_buf,
                self.uber.outlines(),
                &self.atlas,
                &new_tex,
                &self.image_sampler,
                None,
                sib_view_mip,
            );
            self.images[j] = Some((ImageSlotTexture::Shared(new_tex.clone()), bind));
            self.uploads.block_images.mip_levels[j] = sib_view_mip;
            self.layers.bump_image_version(j);
            if j < images.pages.len() {
                self.layers.sync_uploaded_image_slots(j, images);
            }
            self.layers.invalidate_caches_for_image_page(j);
            self.layers.bump_image_page_content(j);
            *dropped_or_replaced = true;
            migrated = migrated.saturating_add(1);
        }
        let old_entry = shared_map_mut(&mut self.uploads.block_images, kind).insert(
            source_id,
            BlockGpuTexture {
                texture: texture.into(),
                generation,
                alloc_id,
                format,
                base_mip,
                mip_count,
                ref_count: migrated,
            },
        );
        if let Some(old) = old_entry {
            if old.texture.as_ref() == &new_tex {
                drop(old.texture.into_inner());
            } else {
                drop(old);
            }
        }
        Some((new_tex, mip_level - base_mip, current_replaced))
    }

    /// Binds `self.images[index]` to shared `tex` at `view_mip` when not already bound identically,
    /// returning `true` if the slot changed. Increments the target entry's refcount before
    /// unbinding the previous slot binding so rebinding a sole holder never evicts the entry.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn bind_shared_image_page(
        &mut self,
        device: &rune_gpu::Device,
        images: &ImageAtlas,
        index: usize,
        kind: PageTexKind,
        key: (u64, u32, u64, u64),
        tex: rune_gpu::Texture,
        view_mip: u32,
        is_new_append: bool,
        prior_replaced: bool,
        dropped_or_replaced: &mut bool,
    ) -> bool {
        let same_binding = !prior_replaced
            && self.uploads.block_images.keys[index] == Some(key)
            && self.uploads.block_images.page_kinds[index] == Some(kind)
            && self.uploads.block_images.mip_levels[index] == view_mip
            && self.images[index].as_ref().is_some_and(|(t, _)| *t == tex);
        if same_binding {
            return false;
        }
        if let Some(entry) = shared_map_mut(&mut self.uploads.block_images, kind).get_mut(&key.0) {
            entry.ref_count = entry.ref_count.saturating_add(1);
        }
        let replaced = prior_replaced | self.unbind_image_page(index, images);
        *dropped_or_replaced |= replaced;
        let bind = Self::image_bind_group_mip(
            device,
            &self.bind_layout,
            &self.globals,
            &self.spatial_buf,
            self.uber.outlines(),
            &self.atlas,
            &tex,
            &self.image_sampler,
            None,
            view_mip,
        );
        self.images[index] = Some((ImageSlotTexture::Shared(tex), bind));
        self.uploads.block_images.mip_levels[index] = view_mip;
        self.uploads.block_images.keys[index] = Some(key);
        self.uploads.block_images.page_kinds[index] = Some(kind);
        if is_new_append && !replaced {
            self.layers.bump_image_version_preserving_uvs(index);
        } else {
            self.layers.bump_image_version(index);
        }
        self.layers.sync_uploaded_image_slots(index, images);
        self.layers.invalidate_caches_for_image_page(index);
        self.layers.bump_image_page_content(index);
        true
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub(crate) fn move_disabled_compression_key(&self, old_key: u64, new_key: u64) {
        let disabled = self.uploads.block_images.disabled_compression_features;
        if old_key != new_key && !disabled.is_empty() {
            crate::upload::worker::set_disabled_compression_features(old_key, rune_gpu::Features::empty());
            crate::upload::worker::set_disabled_compression_features(new_key, disabled);
        }
    }

    /// Binds one per-mip native block texture published by `ImageUploadWorker` (view mip 0) as a
    /// non-owning `ImageSlotTexture::Shared` handle without inserting into `block_images.textures`
    /// or re-attaching `GpuBudget` head control.
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn bind_worker_per_mip_page(
        &mut self,
        device: &rune_gpu::Device,
        images: &ImageAtlas,
        index: usize,
        key: (u64, u32, u64, u64),
        tex: rune_gpu::Texture,
        is_new_append: bool,
        dropped_or_replaced: &mut bool,
    ) -> bool {
        let same_binding = self.uploads.block_images.keys[index] == Some(key)
            && self.uploads.block_images.page_kinds[index] == Some(PageTexKind::WorkerMip)
            && self.uploads.block_images.mip_levels[index] == 0
            && self.images[index].as_ref().is_some_and(|(t, _)| *t == tex);
        if same_binding {
            return false;
        }
        let replaced = self.unbind_image_page(index, images);
        *dropped_or_replaced |= replaced;
        let bind = Self::image_bind_group_mip(
            device,
            &self.bind_layout,
            &self.globals,
            &self.spatial_buf,
            self.uber.outlines(),
            &self.atlas,
            &tex,
            &self.image_sampler,
            None,
            0,
        );
        self.images[index] = Some((ImageSlotTexture::Shared(tex), bind));
        self.uploads.block_images.mip_levels[index] = 0;
        self.uploads.block_images.keys[index] = Some(key);
        self.uploads.block_images.page_kinds[index] = Some(PageTexKind::WorkerMip);
        if is_new_append && !replaced {
            self.layers.bump_image_version_preserving_uvs(index);
        } else {
            self.layers.bump_image_version(index);
        }
        self.layers.sync_uploaded_image_slots(index, images);
        self.layers.invalidate_caches_for_image_page(index);
        self.layers.bump_image_page_content(index);
        true
    }

    /// Adopts an off-UI-thread uploaded standalone multi-mip RGBA8 texture for `index` in O(1),
    /// or uploads synchronously on `wasm32` / frame-0 headless draws where no worker texture was
    /// pre-published (#6107). Returns `true` when this page still needs a retry on a future frame.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upload_standalone_page(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut ImageAtlas,
        index: usize,
        meta: StandalonePageMeta,
        #[cfg(not(target_arch = "wasm32"))] uploader_key: Option<u64>,
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        mipmap_encoder: &mut Option<rune_gpu::CommandEncoder>,
        is_new_append: bool,
        dropped_or_replaced: &mut bool,
    ) -> bool {
        let key = (meta.source_id, meta.mip_level, meta.generation, meta.gpu_alloc_id);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dev_key) = uploader_key
            && let Some(handle) = images.page_gpu_handle(index, dev_key)
            && let Ok(uploaded) = handle.downcast::<crate::upload::worker::UploadedImageTexture>()
            && uploaded.device_key == dev_key
            && uploaded.generation == meta.generation
            && !uploaded.is_block_native
            && mip_covers(uploaded.base_mip, uploaded.mip_count, meta.mip_level)
        {
            images.mark_standalone_page_uploaded(index);
            if !images.is_gpu_budget_active() {
                let active = images.active_gpu_slot_ptrs();
                crate::upload::worker::touch_active_for_device(dev_key, &active, rune_core::time::now());
            }
            let Some((tex, view_mip, prior_replaced)) = self.ensure_shared_standalone_entry(
                device,
                images,
                index,
                meta.source_id,
                meta.mip_level,
                uploaded.texture.clone(),
                meta.generation,
                meta.gpu_alloc_id,
                uploaded.format,
                uploaded.base_mip,
                uploaded.mip_count,
                true,
                dropped_or_replaced,
            ) else {
                return false;
            };
            if self.bind_shared_image_page(
                device,
                images,
                index,
                PageTexKind::Standalone,
                key,
                tex,
                view_mip,
                is_new_append,
                prior_replaced,
                dropped_or_replaced,
            ) {
                #[cfg(any(test, feature = "test-hooks"))]
                crate::upload::worker::note_texture_adopted();
            }
            return false;
        }

        let need_upload = self
            .uploads
            .block_images
            .standalone_textures
            .get(&meta.source_id)
            .is_none_or(|st| {
                st.generation != meta.generation
                    || st.alloc_id != meta.gpu_alloc_id
                    || !mip_covers(st.base_mip, st.mip_count, meta.mip_level)
            });
        let (tex, view_mip, prior_replaced) = if need_upload {
            let Some(upload) = images.take_standalone_upload(index) else {
                images.request_standalone_reload(index);
                return true;
            };
            let total_mips = if images.is_gpu_budget_active() {
                upload.mip_count().min(meta.mip_count as usize)
            } else {
                upload.mip_count()
            };
            let mut base_mip = 0usize;
            let mut base_dims = (0u32, 0u32);
            while base_mip < total_mips {
                if let Some((w, h)) = upload.mip_dimensions(base_mip)
                    && w > 0
                    && h > 0
                    && w.max(h) <= self.max_texture_dim
                {
                    base_dims = (w, h);
                    break;
                }
                base_mip += 1;
            }
            if base_dims.0 == 0 || base_dims.1 == 0 {
                images.clear_page_uploads(index);
                return false;
            }
            let Ok(base_mip_u32) = u32::try_from(base_mip) else {
                images.clear_page_uploads(index);
                return false;
            };
            let max_gpu_mips = max_mip_level_count(base_dims.0, base_dims.1) as usize;
            let total_mips = total_mips.min(base_mip.saturating_add(max_gpu_mips));
            let Ok(gpu_mips) = u32::try_from(total_mips - base_mip) else {
                images.clear_page_uploads(index);
                return false;
            };
            if !mip_covers(base_mip_u32, gpu_mips, meta.mip_level) {
                images.clear_page_uploads(index);
                return false;
            }
            let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            let (texture, uploaded_mips) = match self.try_upload_external_standalone(
                device,
                queue,
                &upload,
                base_dims.0,
                base_dims.1,
                gpu_mips,
                meta.gamut,
                mipmap_encoder,
            ) {
                ExternalUpload::Uploaded(texture) => (texture, gpu_mips),
                ExternalUpload::Failed => {
                    images.clear_page_uploads(index);
                    return false;
                }
                ExternalUpload::Unavailable => {
                    let Some(texture) = Self::upload_cpu_standalone_texture(
                        device, queue, &upload, format, base_mip, base_dims, gpu_mips, self.max_texture_dim,
                    ) else {
                        images.clear_page_uploads(index);
                        return false;
                    };
                    (texture, gpu_mips)
                }
            };
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            let (texture, uploaded_mips) = if meta.mip_level > base_mip_u32
                && let Some(expand_mips) =
                    (meta.mip_level - base_mip_u32).checked_add(1).map(|m| m.min(gpu_mips))
                && let Some(texture) = Self::try_upload_gpu_mipmapped_standalone(
                    device, queue, &upload, base_mip, base_dims, expand_mips, self.max_texture_dim,
                )
            {
                (texture, expand_mips)
            } else {
                let Some(texture) = Self::upload_cpu_standalone_texture(
                    device, queue, &upload, format, base_mip, base_dims, gpu_mips, self.max_texture_dim,
                ) else {
                    images.clear_page_uploads(index);
                    return false;
                };
                (texture, gpu_mips)
            };
            let uploaded_tex = images.is_gpu_budget_active().then(|| texture.clone());
            let Some(bound) = self.ensure_shared_standalone_entry(
                device,
                images,
                index,
                meta.source_id,
                meta.mip_level,
                texture,
                meta.generation,
                meta.gpu_alloc_id,
                format,
                base_mip_u32,
                uploaded_mips,
                false,
                dropped_or_replaced,
            ) else {
                images.clear_page_uploads(index);
                return false;
            };
            if let Some(tex) = uploaded_tex
                && bound.0 == tex
            {
                let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
                let logical_bytes = crate::residency::texture_logical_bytes(&tex);
                let control = ManagedHeadTexture::new_control(
                    tex,
                    None,
                    self.device_key.as_u64(),
                    supports_purgeable,
                );
                images.attach_budget_head_control(
                    meta.source_id,
                    meta.generation,
                    logical_bytes,
                    control,
                    supports_purgeable,
                );
            }
            images.finish_standalone_upload(index, upload);
            bound
        } else {
            images.mark_standalone_page_uploaded(index);
            let Some(st) = self.uploads.block_images.standalone_textures.get(&meta.source_id) else {
                return true;
            };
            if !mip_covers(st.base_mip, st.mip_count, meta.mip_level) {
                return false;
            }
            (st.texture.clone_handle(), meta.mip_level - st.base_mip, false)
        };
        self.bind_shared_image_page(
            device,
            images,
            index,
            PageTexKind::Standalone,
            key,
            tex,
            view_mip,
            is_new_append,
            prior_replaced,
            dropped_or_replaced,
        );
        false
    }

    /// Allocates an `expand_mips`-level `Rgba8UnormSrgb` `RENDER_ATTACHMENT` texture, uploads only
    /// `upload.mip(base_mip)` (avoiding lazy CPU sub-mip builds on the UI thread), and generates
    /// levels `1..expand_mips` on the GPU via [`rune_gpu::MipmapGenerator`]. Returns `None` on
    /// `Backend::Noop`, unsupported formats, invalid base bytes, or GPU mipmap errors so callers
    /// fall back to [`Self::upload_cpu_standalone_texture`].
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[allow(clippy::too_many_arguments)]
    fn try_upload_gpu_mipmapped_standalone(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        upload: &rune_image::pixels::StandaloneUpload,
        base_mip: usize,
        base_dims: (u32, u32),
        expand_mips: u32,
        max_dim: u32,
    ) -> Option<rune_gpu::Texture> {
        let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
        if expand_mips <= 1
            || expand_mips > max_mip_level_count(base_dims.0, base_dims.1)
            || device.adapter_info().backend == rune_gpu::Backend::Noop
            || !rune_gpu::mipmap::supports_render_downsample_format(format, device.features())
        {
            return None;
        }
        let (w, h, bytes) = upload.mip(base_mip)?;
        if (w, h) != base_dims { return None; }
        let bytes_per_row = checked_rgba_write_layout(w, h, max_dim, bytes.len())?;
        let texture =
            Self::external_standalone_image_texture(device, base_dims.0, base_dims.1, expand_mips);
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_write();
        queue.write_texture(
            rune_gpu::TexelCopyTextureInfo {
                texture: &texture, mip_level: 0, origin: rune_gpu::Origin3d::ZERO,
                aspect: rune_gpu::TextureAspect::All,
            },
            bytes,
            rune_gpu::TexelCopyBufferLayout {
                offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: Some(h),
            },
            rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let mut enc = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
            label: Some("standalone image mipmaps"),
        });
        let (res, errors) = rune_gpu::health::with_error_scopes(device, || {
            rune_gpu::MipmapGenerator::new(device).generate(&mut enc, &texture)
        });
        if res.is_err()
            || errors.memory.is_some()
            || errors.internal.is_some()
            || errors.validation.is_some()
        {
            return None;
        }
        queue.submit([enc.finish()]);
        Some(texture)
    }

    /// Uploads every required mip `0..gpu_mips` from CPU memory, returning `None` if any mip level
    /// is missing so callers never publish or mark a half-populated texture uploaded.
    #[allow(clippy::too_many_arguments)]
    fn upload_cpu_standalone_texture(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        upload: &rune_image::pixels::StandaloneUpload,
        format: rune_gpu::TextureFormat,
        base_mip: usize,
        base_dims: (u32, u32),
        gpu_mips: u32,
        max_dim: u32,
    ) -> Option<rune_gpu::Texture> {
        if gpu_mips == 0 || gpu_mips > max_mip_level_count(base_dims.0, base_dims.1) {
            return None;
        }
        let mut levels = Vec::with_capacity(gpu_mips as usize);
        for lv in 0..gpu_mips {
            let (w, h, bytes) = upload.mip(base_mip + lv as usize)?;
            let exp_w = base_dims.0.checked_shr(lv).unwrap_or(0).max(1);
            let exp_h = base_dims.1.checked_shr(lv).unwrap_or(0).max(1);
            if w != exp_w || h != exp_h {
                return None;
            }
            let bytes_per_row = checked_rgba_write_layout(w, h, max_dim, bytes.len())?;
            levels.push((lv, w, h, bytes_per_row, bytes));
        }
        let texture =
            Self::standalone_image_texture(device, format, base_dims.0, base_dims.1, gpu_mips);
        for (lv, w, h, bytes_per_row, bytes) in levels {
            #[cfg(any(test, feature = "test-hooks"))]
            crate::upload::worker::note_texture_write();
            queue.write_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: lv,
                    origin: rune_gpu::Origin3d::ZERO,
                    aspect: rune_gpu::TextureAspect::All,
                },
                bytes,
                rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(h),
                },
                rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
        }
        Some(texture)
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[allow(clippy::too_many_arguments)]
    fn try_upload_external_standalone(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        upload: &rune_image::pixels::StandaloneUpload,
        width: u32,
        height: u32,
        gpu_mips: u32,
        gamut: rune_image::ColorGamut,
        mipmap_encoder: &mut Option<rune_gpu::CommandEncoder>,
    ) -> ExternalUpload {
        struct ReleaseGuard<'a>(&'a rune_image::pixels::StandaloneUpload);
        impl Drop for ReleaseGuard<'_> {
            fn drop(&mut self) {
                self.0.release_external_gpu_source();
            }
        }

        if !upload.has_external_gpu_source() {
            return ExternalUpload::Unavailable;
        }
        // Create the destination texture before acquiring the external source so a synchronous JS
        // throw from `createTexture` under `panic = "abort"` never leaves a staging canvas behind.
        let texture = Self::external_standalone_image_texture(device, width, height, gpu_mips);
        let Some(raw_source) = upload.take_external_gpu_source(width, height) else {
            return ExternalUpload::Unavailable;
        };
        // Bind the guard before `raw_source` so `raw_source` drops first on early return; also
        // release explicitly right after the `catch`-wrapped copy so cleanup runs even under
        // `panic = "abort"` (where JS throws do not unwind Rust `Drop` handlers).
        let release_guard = ReleaseGuard(upload);
        let raw_source = raw_source;
        let Some(source) = rune_gpu::ExternalImageSource::from_any_js(&*raw_source) else {
            return ExternalUpload::Unavailable;
        };
        let color_space = match gamut {
            rune_image::ColorGamut::DisplayP3 => rune_gpu::PredefinedColorSpace::DisplayP3,
            _ => rune_gpu::PredefinedColorSpace::Srgb,
        };
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_write();
        // `WebBitmap` is only created for provably opaque images (`A == 1.0`), where browser
        // `copyExternalImageToTexture` premultiplication matches linear-light premultiplication.
        let copy_res = queue.try_copy_external_image_to_texture(
            &rune_gpu::CopyExternalImageSourceInfo {
                source,
                origin: rune_gpu::Origin2d::ZERO,
                flip_y: false,
            },
            rune_gpu::CopyExternalImageDestInfo {
                texture: &texture,
                mip_level: 0,
                origin: rune_gpu::Origin3d::ZERO,
                aspect: rune_gpu::TextureAspect::All,
                color_space,
                premultiplied_alpha: true,
            },
            rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        drop(raw_source);
        upload.release_external_gpu_source();
        std::mem::forget(release_guard);
        if let Err(err) = copy_res {
            web_sys::console::warn_1(
                &format!("rune: copyExternalImageToTexture failed: {err}").into(),
            );
            return ExternalUpload::Failed;
        }
        if gpu_mips > 1 {
            let needs_init = self
                .uploads
                .block_images
                .mipmap_gen
                .as_ref()
                .is_none_or(|(d, _)| d != device);
            if needs_init {
                self.uploads.block_images.mipmap_gen =
                    Some((device.clone(), rune_gpu::MipmapGenerator::new(device)));
            }
            let encoder = mipmap_encoder.get_or_insert_with(|| {
                device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
                    label: Some("standalone image mipmaps"),
                })
            });
            let Some((_, generator)) = self.uploads.block_images.mipmap_gen.as_mut() else {
                return ExternalUpload::Failed;
            };
            if generator.generate(encoder, &texture).is_err() {
                return ExternalUpload::Failed;
            }
        }
        ExternalUpload::Uploaded(texture)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
enum ExternalUpload {
    Unavailable,
    Uploaded(rune_gpu::Texture),
    Failed,
}