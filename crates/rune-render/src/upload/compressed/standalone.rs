//! Standalone multi-mip RGBA8 page adoption and synchronous fallback upload for [`Renderer`].

use rune_image::StandalonePageMeta;
use rune_image::pixels::ImageAtlas;

use super::{ImageSlotTexture, PageTexKind};
use crate::Renderer;

impl Renderer {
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
            && meta.mip_level >= uploaded.base_mip
            && meta.mip_level - uploaded.base_mip < uploaded.mip_count
        {
            let view_mip = meta.mip_level - uploaded.base_mip;
            images.mark_standalone_page_uploaded(index);
            if !images.is_gpu_budget_active() {
                let active = images.active_gpu_slot_ptrs();
                crate::upload::worker::touch_active_for_device(dev_key, &active, rune_core::time::now());
            }
            self.ensure_shared_standalone_entry(
                meta.source_id,
                uploaded.texture.clone(),
                meta.generation,
                meta.gpu_alloc_id,
                uploaded.format,
                uploaded.base_mip,
                uploaded.mip_count,
            );
            let same_binding = self.uploads.block_images.keys[index] == Some(key)
                && self.uploads.block_images.page_kinds[index] == Some(PageTexKind::Standalone)
                && self.uploads.block_images.mip_levels[index] == view_mip
                && self.images[index]
                    .as_ref()
                    .is_some_and(|(t, _)| *t == uploaded.texture);
            if !same_binding {
                let replaced = self.unbind_image_page(index);
                *dropped_or_replaced |= replaced;
                let bind = Self::image_bind_group_mip(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &self.atlas,
                    &uploaded.texture,
                    &self.image_sampler,
                    None,
                    view_mip,
                );
                self.images[index] = Some((ImageSlotTexture::Shared(uploaded.texture.clone()), bind));
                self.uploads.block_images.mip_levels[index] = view_mip;
                self.uploads.block_images.keys[index] = Some(key);
                self.uploads.block_images.page_kinds[index] = Some(PageTexKind::Standalone);
                if let Some(st) = self
                    .uploads
                    .block_images
                    .standalone_textures
                    .get_mut(&meta.source_id)
                {
                    st.ref_count = st.ref_count.saturating_add(1);
                }
                if is_new_append && !replaced {
                    self.layers.bump_image_version_preserving_uvs(index);
                } else {
                    self.layers.bump_image_version(index);
                }
                self.layers.sync_uploaded_image_slots(index, images);
                self.layers.invalidate_caches_for_image_page(index);
                self.layers.bump_image_page_content(index);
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
                    || (meta.gpu_alloc_id != 0 && st.alloc_id != meta.gpu_alloc_id)
                    || meta.mip_level < st.base_mip
                    || meta.mip_level - st.base_mip >= st.mip_count
            });
        if need_upload {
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
            let gpu_mips = (total_mips - base_mip) as u32;
            let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            let texture = match self.try_upload_external_standalone(
                device,
                queue,
                &upload,
                base_dims.0,
                base_dims.1,
                gpu_mips,
                meta.gamut,
                mipmap_encoder,
            ) {
                ExternalUpload::Uploaded(texture) => texture,
                ExternalUpload::Failed => {
                    images.clear_page_uploads(index);
                    return false;
                }
                ExternalUpload::Unavailable => {
                    let Some(texture) = Self::upload_cpu_standalone_texture(
                        device, queue, &upload, format, base_mip, base_dims, gpu_mips,
                    ) else {
                        images.clear_page_uploads(index);
                        return false;
                    };
                    texture
                }
            };
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            let Some(texture) = Self::upload_cpu_standalone_texture(
                device, queue, &upload, format, base_mip, base_dims, gpu_mips,
            ) else {
                images.clear_page_uploads(index);
                return false;
            };
            if images.is_gpu_budget_active() {
                let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
                let logical_bytes = crate::residency::texture_logical_bytes(&texture);
                let control = crate::upload::head_control::ManagedHeadTexture::new_control(
                    texture.clone(),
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
            self.ensure_shared_standalone_entry(
                meta.source_id,
                texture,
                meta.generation,
                meta.gpu_alloc_id,
                format,
                base_mip as u32,
                gpu_mips,
            );
            images.finish_standalone_upload(index, upload);
        } else {
            images.mark_standalone_page_uploaded(index);
        }
        let Some(st) = self.uploads.block_images.standalone_textures.get(&meta.source_id) else {
            return true;
        };
        if meta.mip_level < st.base_mip || meta.mip_level - st.base_mip >= st.mip_count {
            return false;
        }
        let view_mip = meta.mip_level - st.base_mip;
        let tex = st.texture.clone_handle();
        let same_binding = self.uploads.block_images.keys[index] == Some(key)
            && self.uploads.block_images.page_kinds[index] == Some(PageTexKind::Standalone)
            && self.uploads.block_images.mip_levels[index] == view_mip
            && self.images[index].as_ref().is_some_and(|(t, _)| *t == tex);
        if !same_binding {
            let replaced = self.unbind_image_page(index);
            *dropped_or_replaced |= replaced;
            let bind = Self::image_bind_group_mip(
                device,
                &self.bind_layout,
                &self.globals,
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
            self.uploads.block_images.page_kinds[index] = Some(PageTexKind::Standalone);
            if let Some(st) = self
                .uploads
                .block_images
                .standalone_textures
                .get_mut(&meta.source_id)
            {
                st.ref_count = st.ref_count.saturating_add(1);
            }
            if is_new_append && !replaced {
                self.layers.bump_image_version_preserving_uvs(index);
            } else {
                self.layers.bump_image_version(index);
            }
            self.layers.sync_uploaded_image_slots(index, images);
            self.layers.invalidate_caches_for_image_page(index);
            self.layers.bump_image_page_content(index);
        }
        false
    }

    /// Uploads every required mip `0..gpu_mips` from CPU memory, returning `None` if any mip level
    /// is missing so callers never publish or mark a half-populated texture uploaded.
    fn upload_cpu_standalone_texture(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        upload: &rune_image::pixels::StandaloneUpload,
        format: rune_gpu::TextureFormat,
        base_mip: usize,
        base_dims: (u32, u32),
        gpu_mips: u32,
    ) -> Option<rune_gpu::Texture> {
        let mut texture: Option<rune_gpu::Texture> = None;
        for lv in 0..gpu_mips {
            let (w, h, bytes) = upload.mip(base_mip + lv as usize)?;
            let tex = texture.get_or_insert_with(|| {
                Self::standalone_image_texture(device, format, base_dims.0, base_dims.1, gpu_mips)
            });
            #[cfg(any(test, feature = "test-hooks"))]
            crate::upload::worker::note_texture_write();
            queue.write_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: lv,
                    origin: rune_gpu::Origin3d::ZERO,
                    aspect: rune_gpu::TextureAspect::All,
                },
                bytes,
                rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: Some(h),
                },
                rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
        }
        texture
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