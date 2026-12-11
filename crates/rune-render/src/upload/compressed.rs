//! Per-image GPU block-compressed (ASTC LDR and BC7) texture upload, mip-view binding,
//! software RGBA8 fallback when the device lacks the format's feature, and unique-texture
//! accounting for [`Renderer`].

use rune_image::pixels::ImageAtlas;
use rune_image::{BlockFormat, BlockPageMeta, StandalonePageMeta};

use crate::Renderer;

/// Shared multi-mip GPU texture owned by one standalone or block-compressed image (`source_id`).
///
/// Multiple `ImageAtlas` pages viewing different mip levels of the same image bind different
/// `base_mip_level` views of this single `wgpu::Texture` so the GPU stores each mip chain once.
pub(crate) struct BlockGpuTexture {
    pub(crate) texture: wgpu::Texture,
    pub(crate) generation: u64,
    pub(crate) format: wgpu::TextureFormat,
    pub(crate) base_mip: u32,
    pub(crate) mip_count: u32,
}

/// Per-renderer block-compressed and standalone multi-mip image binding state.
pub(crate) struct BlockImageState {
    pub(crate) mip_levels: Vec<u32>,
    pub(crate) keys: Vec<Option<(u64, u32, u64)>>,
    pub(crate) textures: rustc_hash::FxHashMap<u64, BlockGpuTexture>,
    pub(crate) standalone_textures: rustc_hash::FxHashMap<u64, BlockGpuTexture>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) disabled_compression_features: wgpu::Features,
}

impl Default for BlockImageState {
    fn default() -> Self {
        Self {
            mip_levels: Vec::new(),
            keys: Vec::new(),
            textures: rustc_hash::FxHashMap::default(),
            standalone_textures: rustc_hash::FxHashMap::default(),
            #[cfg(any(test, feature = "test-hooks"))]
            disabled_compression_features: wgpu::Features::empty(),
        }
    }
}

/// Maps `(BlockFormat, srgb)` to its exact `wgpu::TextureFormat`.
pub(crate) fn block_wgpu_format(format: BlockFormat, srgb: bool) -> wgpu::TextureFormat {
    use wgpu::{AstcBlock as B, AstcChannel as C, TextureFormat as F};
    match format {
        BlockFormat::Bc7 => {
            if srgb { F::Bc7RgbaUnormSrgb } else { F::Bc7RgbaUnorm }
        }
        BlockFormat::Astc { w, h } => {
            let block = match (w, h) {
                (4, 4) => B::B4x4,
                (5, 4) => B::B5x4,
                (5, 5) => B::B5x5,
                (6, 5) => B::B6x5,
                (6, 6) => B::B6x6,
                (8, 5) => B::B8x5,
                (8, 6) => B::B8x6,
                (8, 8) => B::B8x8,
                (10, 5) => B::B10x5,
                (10, 6) => B::B10x6,
                (10, 8) => B::B10x8,
                (10, 10) => B::B10x10,
                (12, 10) => B::B12x10,
                _ => B::B12x12,
            };
            let channel = if srgb { C::UnormSrgb } else { C::Unorm };
            F::Astc { block, channel }
        }
    }
}

/// Whether rounding level 0 up to `(phys_w, phys_h)` preserves the exact block grid at every
/// sub-mip `0..mip_count` of `virt` (`base_size`).
pub(crate) fn all_mip_block_grids_match(
    virt: [u32; 2],
    phys: [u32; 2],
    mip_count: u32,
    bw: u32,
    bh: u32,
) -> bool {
    for lv in 0..mip_count {
        let vw = virt[0].checked_shr(lv).unwrap_or(0).max(1);
        let vh = virt[1].checked_shr(lv).unwrap_or(0).max(1);
        let pw = phys[0].checked_shr(lv).unwrap_or(0).max(1);
        let ph = phys[1].checked_shr(lv).unwrap_or(0).max(1);
        if vw.div_ceil(bw) != pw.div_ceil(bw) || vh.div_ceil(bh) != ph.div_ceil(bh) {
            return false;
        }
    }
    true
}

impl Renderer {
    /// Returns the device's compression features minus any test-hook mask.
    #[inline]
    pub(crate) fn effective_compression_features(&self, device: &wgpu::Device) -> wgpu::Features {
        let feats = device.features();
        #[cfg(any(test, feature = "test-hooks"))]
        let feats = feats - self.uploads.block_images.disabled_compression_features;
        feats
    }

    #[inline]
    pub(crate) fn supports_block_format_pub(&self, device: &wgpu::Device, format: BlockFormat) -> bool {
        self.supports_block_format(device, format)
    }

    #[inline]
    fn supports_block_format(&self, device: &wgpu::Device, format: BlockFormat) -> bool {
        let feats = self.effective_compression_features(device);
        match format {
            BlockFormat::Bc7 => feats.contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
            BlockFormat::Astc { .. } => feats.contains(wgpu::Features::TEXTURE_COMPRESSION_ASTC),
        }
    }

    /// Test hook: hides the listed compression features from [`Renderer::upload_images`] so
    /// software ASTC/BC7 fallback can be exercised deterministically on hardware that supports
    /// them.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_disabled_compression_features(&mut self, features: wgpu::Features) {
        self.uploads.block_images.disabled_compression_features = features;
    }

    /// Calls `f(page_index, texture)` once per distinct underlying GPU image texture (deduplicating
    /// shared multi-mip block textures bound across sibling mip pages).
    pub(crate) fn for_each_unique_image_texture(&self, mut f: impl FnMut(usize, &wgpu::Texture)) {
        let blocks = &self.uploads.block_images;
        if blocks.textures.is_empty() && blocks.standalone_textures.is_empty() {
            for (idx, slot) in self.images.iter().enumerate() {
                if let Some((tex, _)) = slot {
                    f(idx, tex);
                }
            }
            return;
        }
        let mut seen: Vec<u64> =
            Vec::with_capacity(blocks.textures.len() + blocks.standalone_textures.len());
        for (idx, slot) in self.images.iter().enumerate() {
            let Some((tex, _)) = slot else { continue };
            if let Some(Some((source_id, _, _))) = blocks.keys.get(idx)
                && (blocks.textures.contains_key(source_id)
                    || blocks.standalone_textures.contains_key(source_id))
            {
                if seen.contains(source_id) {
                    continue;
                }
                seen.push(*source_id);
            }
            f(idx, tex);
        }
    }

    /// Adopts an off-UI-thread uploaded standalone multi-mip RGBA8 texture for `index` in O(1),
    /// or uploads synchronously on `wasm32` / frame-0 headless draws where no worker texture was
    /// pre-published (#6107).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upload_standalone_page(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut ImageAtlas,
        index: usize,
        meta: StandalonePageMeta,
        #[cfg(not(target_arch = "wasm32"))] uploader_key: Option<u64>,
        dropped_or_replaced: &mut bool,
    ) {
        let key = (meta.source_id, meta.mip_level, meta.generation);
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
            self.uploads.block_images.standalone_textures.insert(
                meta.source_id,
                BlockGpuTexture {
                    texture: uploaded.texture.clone(),
                    generation: meta.generation,
                    format: uploaded.format,
                    base_mip: uploaded.base_mip,
                    mip_count: uploaded.mip_count,
                },
            );
            let same_binding = self.uploads.block_images.keys[index] == Some(key)
                && self.uploads.block_images.mip_levels[index] == view_mip
                && self.images[index]
                    .as_ref()
                    .is_some_and(|(t, _)| *t == uploaded.texture);
            if !same_binding {
                let prev = self.images[index].take();
                *dropped_or_replaced |= prev.is_some();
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
                self.images[index] = Some((uploaded.texture.clone(), bind));
                self.uploads.block_images.mip_levels[index] = view_mip;
                self.uploads.block_images.keys[index] = Some(key);
                self.layers.bump_image_version(index);
                self.layers.sync_uploaded_image_slots(index, images);
                self.layers.invalidate_caches_for_image_page(index);
                self.layers.bump_image_page_content(index);
                #[cfg(any(test, feature = "test-hooks"))]
                crate::upload::worker::note_texture_adopted();
            }
            return;
        }

        let need_upload = self
            .uploads
            .block_images
            .standalone_textures
            .get(&meta.source_id)
            .is_none_or(|st| {
                st.generation != meta.generation
                    || meta.mip_level < st.base_mip
                    || meta.mip_level - st.base_mip >= st.mip_count
            });
        if need_upload {
            let Some(upload) = images.take_standalone_upload(index) else {
                images.request_standalone_reload(index);
                return;
            };
            let total_mips = if rune_image::gpu_budget_active() {
                upload.mip_count().min(meta.mip_count as usize)
            } else {
                upload.mip_count()
            };
            let mut base_mip = 0usize;
            let mut base_dims = (0u32, 0u32);
            while base_mip < total_mips {
                if let Some((w, h, _)) = upload.mip(base_mip)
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
                return;
            }
            let gpu_mips = (total_mips - base_mip) as u32;
            let format = wgpu::TextureFormat::Rgba8UnormSrgb;
            let texture = Self::standalone_image_texture(
                device,
                format,
                base_dims.0,
                base_dims.1,
                gpu_mips,
            );
            for lv in 0..gpu_mips {
                if let Some((w, h, bytes)) = upload.mip(base_mip + lv as usize) {
                    #[cfg(any(test, feature = "test-hooks"))]
                    crate::upload::worker::note_texture_write();
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &texture,
                            mip_level: lv,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        bytes,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(w * 4),
                            rows_per_image: Some(h),
                        },
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    );
                }
            }
            if rune_image::gpu_budget_active() {
                let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
                let logical_bytes = crate::residency::texture_logical_bytes(&texture);
                let control = crate::upload::head_control::ManagedHeadTexture::new(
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
            self.uploads.block_images.standalone_textures.insert(
                meta.source_id,
                BlockGpuTexture {
                    texture,
                    generation: meta.generation,
                    format,
                    base_mip: base_mip as u32,
                    mip_count: gpu_mips,
                },
            );
            images.finish_standalone_upload(index, upload);
        } else {
            images.mark_standalone_page_uploaded(index);
        }
        let Some(st) = self.uploads.block_images.standalone_textures.get(&meta.source_id) else {
            return;
        };
        if meta.mip_level < st.base_mip || meta.mip_level - st.base_mip >= st.mip_count {
            return;
        }
        let view_mip = meta.mip_level - st.base_mip;
        let same_binding = self.uploads.block_images.keys[index] == Some(key)
            && self.uploads.block_images.mip_levels[index] == view_mip
            && self.images[index].as_ref().is_some_and(|(t, _)| *t == st.texture);
        if !same_binding {
            let tex = st.texture.clone();
            let prev = self.images[index].take();
            *dropped_or_replaced |= prev.is_some();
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
            self.images[index] = Some((tex, bind));
            self.uploads.block_images.mip_levels[index] = view_mip;
            self.uploads.block_images.keys[index] = Some(key);
            self.layers.bump_image_version(index);
            self.layers.sync_uploaded_image_slots(index, images);
            self.layers.invalidate_caches_for_image_page(index);
            self.layers.bump_image_page_content(index);
        }
    }

    /// Uploads or binds block-compressed page `index` into a dedicated GPU block texture (when
    /// supported by `device`) or a software-decoded RGBA8 fallback texture (when unsupported),
    /// adopting an off-UI-thread pre-uploaded texture in O(1) whenever available.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upload_block_page(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        images: &mut ImageAtlas,
        index: usize,
        meta: BlockPageMeta,
        #[cfg(not(target_arch = "wasm32"))] uploader_key: Option<u64>,
        dropped_or_replaced: &mut bool,
    ) {
        let (bw, bh) = meta.format.block_dimensions();
        let phys_base_w = meta.base_size[0].next_multiple_of(bw);
        let phys_base_h = meta.base_size[1].next_multiple_of(bh);
        let page_w = images.pages[index].width;
        let page_h = images.pages[index].height;
        let phys_page_w = page_w.next_multiple_of(bw);
        let phys_page_h = page_h.next_multiple_of(bh);

        let native_ok = self.supports_block_format(device, meta.format)
            && phys_page_w.max(phys_page_h) <= self.max_texture_dim;
        let target_format = block_wgpu_format(meta.format, meta.srgb);
        let multi_mip_ok = native_ok
            && phys_base_w.max(phys_base_h) <= self.max_texture_dim
            && ((meta.base_size[0].is_multiple_of(bw) && meta.base_size[1].is_multiple_of(bh))
                || meta.mip_count <= 1
                || all_mip_block_grids_match(
                    meta.base_size,
                    [phys_base_w, phys_base_h],
                    meta.mip_count,
                    bw,
                    bh,
                ));

        let key = (meta.source_id, meta.mip_level, meta.generation);

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dev_key) = uploader_key
            && let Some(handle) = images.page_gpu_handle(index, dev_key)
            && let Ok(uploaded) = handle.downcast::<crate::upload::worker::UploadedImageTexture>()
            && uploaded.device_key == dev_key
            && uploaded.generation == meta.generation
            && uploaded.is_block_native == multi_mip_ok
            && (!native_ok || uploaded.is_block_native)
            && meta.mip_level >= uploaded.base_mip
            && meta.mip_level - uploaded.base_mip < uploaded.mip_count
        {
            let view_mip = meta.mip_level - uploaded.base_mip;
            images.mark_block_page_uploaded(index);
            self.uploads.block_images.textures.insert(
                meta.source_id,
                BlockGpuTexture {
                    texture: uploaded.texture.clone(),
                    generation: meta.generation,
                    format: uploaded.format,
                    base_mip: uploaded.base_mip,
                    mip_count: uploaded.mip_count,
                },
            );
            let same_binding = self.uploads.block_images.keys[index] == Some(key)
                && self.uploads.block_images.mip_levels[index] == view_mip
                && self.images[index]
                    .as_ref()
                    .is_some_and(|(t, _)| *t == uploaded.texture);
            if !same_binding {
                let prev = self.images[index].take();
                *dropped_or_replaced |= prev.is_some();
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
                self.images[index] = Some((uploaded.texture.clone(), bind));
                self.uploads.block_images.mip_levels[index] = view_mip;
                self.uploads.block_images.keys[index] = Some(key);
                self.layers.bump_image_version(index);
                self.layers.sync_uploaded_image_slots(index, images);
                self.layers.invalidate_caches_for_image_page(index);
                self.layers.bump_image_page_content(index);
                #[cfg(any(test, feature = "test-hooks"))]
                crate::upload::worker::note_texture_adopted();
            }
            return;
        }

        if multi_mip_ok {
            let need_upload = self.uploads.block_images.textures.get(&meta.source_id).is_none_or(|bt| {
                bt.generation != meta.generation
                    || bt.format != target_format
                    || bt.mip_count != meta.mip_count
            });
            if need_upload {
                let Some(upload) = images.take_block_upload(index) else {
                    images.request_block_reload(index);
                    return;
                };
                let texture = Self::block_image_texture(
                    device,
                    target_format,
                    phys_base_w,
                    phys_base_h,
                    meta.mip_count,
                );
                for lv in 0..meta.mip_count {
                    if let Some((virt_w, virt_h, bytes)) = upload.level(lv as usize) {
                        let pw = virt_w.next_multiple_of(bw);
                        let ph = virt_h.next_multiple_of(bh);
                        let row_bytes = (pw / bw) * 16;
                        let rows = ph / bh;
                        #[cfg(any(test, feature = "test-hooks"))]
                        crate::upload::worker::note_texture_write();
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &texture,
                                mip_level: lv,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            bytes,
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(row_bytes),
                                rows_per_image: Some(rows),
                            },
                            wgpu::Extent3d {
                                width: pw,
                                height: ph,
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                }
                if rune_image::gpu_budget_active() {
                    let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
                    let logical_bytes = crate::residency::texture_logical_bytes(&texture);
                    let control = crate::upload::head_control::ManagedHeadTexture::new(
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
                self.uploads.block_images.textures.insert(
                    meta.source_id,
                    BlockGpuTexture {
                        texture,
                        generation: meta.generation,
                        format: target_format,
                        base_mip: 0,
                        mip_count: meta.mip_count,
                    },
                );
                images.finish_block_upload(index, upload);
            } else {
                images.mark_block_page_uploaded(index);
            }
            let same_binding = self.uploads.block_images.keys[index] == Some(key)
                && self.uploads.block_images.mip_levels[index] == meta.mip_level
                && self.images[index]
                    .as_ref()
                    .is_some_and(|(t, _)| t.format() == target_format && t.mip_level_count() == meta.mip_count);
            if !same_binding {
                let bt_tex = self.uploads.block_images.textures.get(&meta.source_id).unwrap().texture.clone();
                let prev = self.images[index].take();
                *dropped_or_replaced |= prev.is_some();
                let bind = Self::image_bind_group_mip(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &self.atlas,
                    &bt_tex,
                    &self.image_sampler,
                    None,
                    meta.mip_level,
                );
                self.images[index] = Some((bt_tex, bind));
                self.uploads.block_images.mip_levels[index] = meta.mip_level;
                self.uploads.block_images.keys[index] = Some(key);
                self.layers.bump_image_version(index);
                self.layers.sync_uploaded_image_slots(index, images);
                self.layers.invalidate_caches_for_image_page(index);
                self.layers.bump_image_page_content(index);
            }
            return;
        }

        if native_ok {
            // Single-mip native compressed texture when non-block-multiple level 0 cannot share
            // a single WebGPU mip pyramid.
            let same_binding = self.uploads.block_images.keys[index] == Some(key)
                && images.pages[index].dirty.is_none()
                && self.images[index].as_ref().is_some_and(|(t, _)| {
                    t.format() == target_format
                        && t.width() == phys_page_w
                        && t.height() == phys_page_h
                        && t.mip_level_count() == 1
                });
            if same_binding {
                return;
            }
            let Some(upload) = images.take_block_upload(index) else {
                images.request_block_reload(index);
                return;
            };
            let Some((_, _, bytes)) = upload.level(meta.mip_level as usize) else {
                images.clear_page_uploads(index);
                return;
            };
            let prev = self.images[index].take();
            *dropped_or_replaced |= prev.is_some();
            let texture = Self::block_image_texture(device, target_format, phys_page_w, phys_page_h, 1);
            let row_bytes = (phys_page_w / bw) * 16;
            let rows = phys_page_h / bh;
            #[cfg(any(test, feature = "test-hooks"))]
            crate::upload::worker::note_texture_write();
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
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(rows),
                },
                wgpu::Extent3d {
                    width: phys_page_w,
                    height: phys_page_h,
                    depth_or_array_layers: 1,
                },
            );
            if rune_image::gpu_budget_active() {
                let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
                let logical_bytes = crate::residency::texture_logical_bytes(&texture);
                let control = crate::upload::head_control::ManagedHeadTexture::new(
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
            let bind = Self::image_bind_group_mip(
                device,
                &self.bind_layout,
                &self.globals,
                self.uber.outlines(),
                &self.atlas,
                &texture,
                &self.image_sampler,
                None,
                0,
            );
            self.images[index] = Some((texture, bind));
            self.uploads.block_images.mip_levels[index] = 0;
            self.uploads.block_images.keys[index] = Some(key);
            images.finish_block_upload(index, upload);
            self.layers.bump_image_version(index);
            self.layers.sync_uploaded_image_slots(index, images);
            self.layers.invalidate_caches_for_image_page(index);
            self.layers.bump_image_page_content(index);
            return;
        }

        // Software fallback: device lacks ASTC/BC7 (or test hook disabled it). Decode only the
        // drawn mip level to RGBA8 so the image never draws blank.
        let fallback_format = if meta.srgb {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let same_fallback = self.uploads.block_images.keys[index] == Some(key)
            && images.pages[index].dirty.is_none()
            && self.images[index].as_ref().is_some_and(|(t, _)| {
                t.format() == fallback_format && t.width() == page_w && t.height() == page_h
            });
        if same_fallback {
            return;
        }
        let Some(upload) = images.take_block_upload(index) else {
            images.request_block_reload(index);
            return;
        };
        let Some((w, h, rgba)) = upload.decode_level_rgba(meta.mip_level as usize) else {
            images.clear_page_uploads(index);
            return;
        };
        let prev = self.images[index].take();
        *dropped_or_replaced |= prev.is_some();
        let texture = if meta.srgb {
            Self::image_texture(device, w, h)
        } else {
            Self::standalone_image_texture(device, wgpu::TextureFormat::Rgba8Unorm, w, h, 1)
        };
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_write();
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let bind = Self::image_bind_group_mip(
            device,
            &self.bind_layout,
            &self.globals,
            self.uber.outlines(),
            &self.atlas,
            &texture,
            &self.image_sampler,
            None,
            0,
        );
        self.images[index] = Some((texture, bind));
        self.uploads.block_images.mip_levels[index] = 0;
        self.uploads.block_images.keys[index] = Some(key);
        images.finish_block_upload(index, upload);
        self.layers.bump_image_version(index);
        self.layers.sync_uploaded_image_slots(index, images);
        self.layers.invalidate_caches_for_image_page(index);
        self.layers.bump_image_page_content(index);
    }

    /// Drops shared block and standalone GPU textures no longer referenced by any active page.
    pub(crate) fn prune_block_textures(&mut self, images: &ImageAtlas) {
        let gpu_images = &self.images;
        if !self.uploads.block_images.textures.is_empty() {
            self.uploads.block_images.textures.retain(|&source_id, bt| {
                images.pages.iter().enumerate().any(|(idx, p)| {
                    p.is_active()
                        && p.block_meta().is_some_and(|m| {
                            m.source_id == source_id
                                && m.generation == bt.generation
                                && gpu_images.get(idx).and_then(Option::as_ref).is_some_and(|(t, _)| {
                                    t.format() == bt.format && t.mip_level_count() == bt.mip_count
                                })
                        })
                })
            });
        }
        if !self.uploads.block_images.standalone_textures.is_empty() {
            self.uploads.block_images.standalone_textures.retain(|&source_id, st| {
                images.pages.iter().enumerate().any(|(idx, p)| {
                    p.is_active()
                        && p.standalone_meta().is_some_and(|m| {
                            m.source_id == source_id
                                && m.generation == st.generation
                                && gpu_images.get(idx).and_then(Option::as_ref).is_some_and(|(t, _)| {
                                    t.format() == st.format && t.mip_level_count() == st.mip_count
                                })
                        })
                })
            });
        }
    }
}