//! Per-image GPU block-compressed (ASTC LDR and BC7) texture upload, mip-view binding,
//! software RGBA8 fallback when the device lacks the format's feature, O(1) refcounted texture
//! pruning, and unique-texture accounting for [`Renderer`].

mod standalone;

use std::sync::Arc;

use rune_image::pixels::ImageAtlas;
use rune_image::{BlockFormat, BlockPageMeta};

use crate::Renderer;
use crate::upload::head_control::{
    ManagedHeadTexture, OwnedMipGroupControl, OwnedMipGroupLease, checked_block_phys_dims,
    checked_block_write_layout, checked_rgba_write_layout, max_mip_level_count,
    validate_block_upload_mips,
};

/// Image-page GPU texture stored in `Renderer::images`: either solely owned by that page slot
/// (shelf RGBA8, block tail, single-mip block, or software fallback) or a non-owning shared
/// handle whose lifetime is owned by `BlockGpuTexture` or a device-shared pool.
#[doc(hidden)]
pub enum ImageSlotTexture {
    Owned(rune_staging::OwnedTexture),
    Shared(rune_gpu::Texture),
}

impl std::ops::Deref for ImageSlotTexture {
    type Target = rune_gpu::Texture;

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Owned(t) => t,
            Self::Shared(t) => t,
        }
    }
}

impl AsRef<rune_gpu::Texture> for ImageSlotTexture {
    #[inline]
    fn as_ref(&self) -> &rune_gpu::Texture {
        self
    }
}

impl PartialEq<rune_gpu::Texture> for ImageSlotTexture {
    #[inline]
    fn eq(&self, other: &rune_gpu::Texture) -> bool {
        self.as_ref() == other
    }
}

/// Shared multi-mip GPU texture owned by one standalone or block-compressed image (`source_id`).
///
/// Multiple `ImageAtlas` pages viewing different mip levels of the same image bind different
/// `base_mip_level` views of this single `wgpu::Texture` so the GPU stores each mip chain once.
#[doc(hidden)]
pub struct BlockGpuTexture {
    pub(crate) texture: rune_staging::OwnedTexture,
    pub(crate) generation: u64,
    pub(crate) alloc_id: u64,
    pub(crate) format: rune_gpu::TextureFormat,
    pub(crate) base_mip: u32,
    pub(crate) mip_count: u32,
    /// Active `Renderer::images` slots currently binding a view of this texture (O(1) pruning).
    #[doc(hidden)] pub ref_count: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PageTexKind {
    Block,
    Standalone,
    #[cfg(not(target_arch = "wasm32"))]
    SharedTail(u64, u64),
    #[cfg(not(target_arch = "wasm32"))]
    WorkerMip,
}

/// Per-renderer block-compressed, standalone multi-mip, and O(changed) dirty-sync image state.
#[doc(hidden)]
pub struct BlockImageState {
    #[doc(hidden)]
    pub mip_levels: Vec<u32>,
    pub(crate) keys: Vec<Option<(u64, u32, u64, u64)>>,
    pub(crate) page_kinds: Vec<Option<PageTexKind>>,
    pub(crate) page_rings: Vec<Option<crate::upload::page_ring::PageTextureRing>>,
    /// Monotonic bind-group generation bumped by `Renderer::rebind_all` so parked ring spares
    /// lazily rebuild obsolete bind groups on rotation instead of restoring stale atlas/outline binds.
    pub(crate) bind_gen: u64,
    pub(crate) textures: rune_core::fx::FxHashMap<u64, BlockGpuTexture>,
    #[doc(hidden)]
    pub standalone_textures: rune_core::fx::FxHashMap<u64, BlockGpuTexture>,
    /// Shared residency control groups for single-mip owned block heads keyed by `(source_id, generation)`.
    pub(crate) owned_head_groups:
        rune_core::fx::FxHashMap<(u64, u64), (Arc<OwnedMipGroupControl>, Arc<OwnedMipGroupLease>)>,
    /// Dirty-page incremental sync cursor matching the last uploaded `ImageAtlas`.
    pub(crate) last_atlas_id: Option<u64>,
    pub(crate) last_full_sync_epoch: u64,
    pub(crate) last_dirty_epoch: u64,
    pub(crate) last_layout_gen: u64,
    pub(crate) needs_full_sync: bool,
    /// Page indices that could not bind on a prior frame (e.g. awaiting async reload/upload).
    pub(crate) retry_pages: Vec<usize>,
    /// Reusable scratch buffer for draining `ImageAtlas::take_dirty_pages` with 0 allocations.
    pub(crate) dirty_scratch: Vec<usize>,
    /// Lazily constructed GPU mipmap generator for external `ImageBitmap` standalone uploads.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) mipmap_gen: Option<(rune_gpu::Device, rune_gpu::MipmapGenerator)>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) disabled_compression_features: rune_gpu::Features,
}

impl Default for BlockImageState {
    fn default() -> Self {
        Self {
            mip_levels: Vec::new(),
            keys: Vec::new(),
            page_kinds: Vec::new(),
            page_rings: Vec::new(),
            bind_gen: 0,
            textures: rune_core::fx::FxHashMap::default(),
            standalone_textures: rune_core::fx::FxHashMap::default(),
            owned_head_groups: rune_core::fx::FxHashMap::default(),
            last_atlas_id: None,
            last_full_sync_epoch: 0,
            last_dirty_epoch: 0,
            last_layout_gen: 0,
            needs_full_sync: true,
            retry_pages: Vec::new(),
            dirty_scratch: Vec::new(),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            mipmap_gen: None,
            #[cfg(any(test, feature = "test-hooks"))]
            disabled_compression_features: rune_gpu::Features::empty(),
        }
    }
}

/// Whether `mip_level` lies inside the non-empty, non-overflowing range `base_mip..base_mip + mip_count`.
#[inline]
const fn mip_covers(base_mip: u32, mip_count: u32, mip_level: u32) -> bool {
    mip_count > 0
        && base_mip.checked_add(mip_count).is_some()
        && mip_level >= base_mip
        && mip_level - base_mip < mip_count
}

#[inline]
fn shared_map(
    blocks: &BlockImageState,
    kind: PageTexKind,
) -> &rune_core::fx::FxHashMap<u64, BlockGpuTexture> {
    match kind {
        PageTexKind::Standalone => &blocks.standalone_textures,
        PageTexKind::Block => &blocks.textures,
        #[cfg(not(target_arch = "wasm32"))]
        PageTexKind::SharedTail(_, _) | PageTexKind::WorkerMip => unreachable!("non-map page kind"),
    }
}

#[inline]
fn shared_map_mut(
    blocks: &mut BlockImageState,
    kind: PageTexKind,
) -> &mut rune_core::fx::FxHashMap<u64, BlockGpuTexture> {
    match kind {
        PageTexKind::Standalone => &mut blocks.standalone_textures,
        PageTexKind::Block => &mut blocks.textures,
        #[cfg(not(target_arch = "wasm32"))]
        PageTexKind::SharedTail(_, _) | PageTexKind::WorkerMip => unreachable!("non-map page kind"),
    }
}

/// Maps `(BlockFormat, srgb)` to its exact `wgpu::TextureFormat`.
pub(crate) fn block_wgpu_format(format: BlockFormat, srgb: bool) -> rune_gpu::TextureFormat {
    use rune_gpu::{AstcBlock as B, AstcChannel as C, TextureFormat as F};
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

/// Returns whether `device` supports `format` after subtracting `disabled` (test-hook mask).
#[inline]
pub(crate) fn supports_block_format_with(device: &rune_gpu::Device, disabled: rune_gpu::Features, format: BlockFormat) -> bool {
    let feats = device.features() - disabled;
    match format {
        BlockFormat::Bc7 => feats.contains(rune_gpu::Features::TEXTURE_COMPRESSION_BC),
        BlockFormat::Astc { .. } => feats.contains(rune_gpu::Features::TEXTURE_COMPRESSION_ASTC),
    }
}

impl Renderer {
    /// Returns the device's compression features minus any test-hook mask.
    #[inline]
    pub(crate) fn effective_compression_features(&self, device: &rune_gpu::Device) -> rune_gpu::Features {
        let feats = device.features();
        #[cfg(any(test, feature = "test-hooks"))] let feats = feats - self.uploads.block_images.disabled_compression_features;
        feats
    }
    #[inline] pub(crate) fn supports_block_format_pub(&self, device: &rune_gpu::Device, format: BlockFormat) -> bool { self.supports_block_format(device, format) }
    #[inline]
    fn supports_block_format(&self, device: &rune_gpu::Device, format: BlockFormat) -> bool {
        #[cfg(any(test, feature = "test-hooks"))] let disabled = self.uploads.block_images.disabled_compression_features;
        #[cfg(not(any(test, feature = "test-hooks")))] let disabled = rune_gpu::Features::empty();
        supports_block_format_with(device, disabled, format)
    }
    /// Test hook: hides the listed compression features from [`Renderer::upload_images`] and the
    /// matching device's off-thread upload worker so software ASTC/BC7 fallback can be exercised.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_disabled_compression_features(&mut self, features: rune_gpu::Features) {
        self.uploads.block_images.disabled_compression_features = features;
        #[cfg(not(target_arch = "wasm32"))] crate::upload::worker::set_disabled_compression_features(self.device_key.as_u64(), features);
    }

    /// Releases the binding at `self.images[index]` and decrements its shared texture refcount
    /// in O(1), immediately dropping unused shared block/standalone textures with zero scans.
    #[doc(hidden)]
    pub fn unbind_image_page(&mut self, index: usize, images: &ImageAtlas) -> bool {
        let had = self.images.get_mut(index).and_then(Option::take).is_some();
        if let Some(ring) = self.uploads.block_images.page_rings.get_mut(index) {
            *ring = None;
        }
        if let Some(m) = self.uploads.block_images.mip_levels.get_mut(index) {
            *m = 0;
        }
        let old_key = self.uploads.block_images.keys.get_mut(index).and_then(Option::take);
        let old_kind = self
            .uploads
            .block_images
            .page_kinds
            .get_mut(index)
            .and_then(Option::take);
        match (old_kind, old_key) {
            (Some(kind), Some((source_id, _, generation, alloc_id))) => match kind {
                PageTexKind::Block => {
                    if let Some(bt) = self.uploads.block_images.textures.get_mut(&source_id)
                        && bt.generation == generation
                        && bt.alloc_id == alloc_id
                    {
                        bt.ref_count = bt.ref_count.saturating_sub(1);
                        if bt.ref_count == 0 {
                            self.uploads.block_images.textures.remove(&source_id);
                        }
                    }
                }
                PageTexKind::Standalone => {
                    if let Some(st) = self.uploads.block_images.standalone_textures.get_mut(&source_id)
                        && st.generation == generation
                        && st.alloc_id == alloc_id
                    {
                        st.ref_count = st.ref_count.saturating_sub(1);
                        if st.ref_count == 0 {
                            self.uploads.block_images.standalone_textures.remove(&source_id);
                        }
                    }
                }
                #[cfg(not(target_arch = "wasm32"))]
                PageTexKind::SharedTail(_, _) | PageTexKind::WorkerMip => {}
            },
            (None, Some((source_id, mip_level, generation, _))) => {
                let group_key = (source_id, generation);
                let update = self
                    .uploads
                    .block_images
                    .owned_head_groups
                    .get_mut(&group_key)
                    .map(|(group, lease)| {
                        let (removed, remaining) = group.remove_mip(mip_level);
                        match remaining {
                            Some(remaining_bytes) if removed && remaining_bytes > 0 => {
                                let new_lease = OwnedMipGroupLease::new(Arc::clone(group));
                                let old_lease = std::mem::replace(lease, Arc::clone(&new_lease));
                                (
                                    false,
                                    false,
                                    Some((old_lease, new_lease, remaining_bytes, group.supports_purgeable())),
                                )
                            }
                            None => (true, removed, None),
                            Some(_) => (false, false, None),
                        }
                    });
                if let Some((empty, clear_bytes, reattach)) = update {
                    if empty {
                        if let Some((_, old_lease)) =
                            self.uploads.block_images.owned_head_groups.remove(&group_key)
                        {
                            old_lease.disarm_for_replace();
                            if clear_bytes {
                                images.attach_budget_head_control(
                                    source_id, generation, 0, old_lease, false,
                                );
                            }
                        }
                    } else if let Some((old_lease, new_lease, remaining_bytes, supports_purgeable)) =
                        reattach
                    {
                        old_lease.disarm_for_replace();
                        images.attach_budget_head_control(
                            source_id,
                            generation,
                            remaining_bytes,
                            new_lease,
                            supports_purgeable,
                        );
                    }
                }
            }
            _ => {}
        }
        if had {
            self.layers.bump_image_structural_gen_only();
        }
        had
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_shared_block_entry(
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
            PageTexKind::Block,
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

    /// Calls `f(page_index, texture)` once per distinct underlying GPU image texture in O(M) time
    /// (deduplicating shared multi-mip block/standalone textures only when a slot still binds the
    /// live map entry's exact `(kind, source_id, generation, alloc_id)` and texture handle).
    #[doc(hidden)]
    pub fn for_each_unique_image_texture(&self, mut f: impl FnMut(usize, &rune_gpu::Texture)) {
        let blocks = &self.uploads.block_images;
        if blocks.textures.is_empty() && blocks.standalone_textures.is_empty() {
            for (idx, slot) in self.images.iter().enumerate() {
                if let Some((tex, _)) = slot {
                    f(idx, tex);
                }
                if let Some(Some(ring)) = blocks.page_rings.get(idx) {
                    for spare in ring.spares() {
                        f(idx, spare);
                    }
                }
            }
            return;
        }
        let mut seen: rune_core::fx::FxHashSet<(PageTexKind, u64, u64, u64)> =
            rune_core::fx::FxHashSet::with_capacity_and_hasher(
                blocks.textures.len() + blocks.standalone_textures.len(),
                Default::default(),
            );
        for (idx, slot) in self.images.iter().enumerate() {
            let Some((tex, _)) = slot else { continue };
            if let Some(kind @ (PageTexKind::Block | PageTexKind::Standalone)) =
                blocks.page_kinds.get(idx).copied().flatten()
                && let Some((source_id, _, generation, alloc_id)) =
                    blocks.keys.get(idx).copied().flatten()
                && shared_map(blocks, kind).get(&source_id).is_some_and(|e| {
                    e.generation == generation
                        && e.alloc_id == alloc_id
                        && e.texture.as_ref() == tex.as_ref()
                })
                && !seen.insert((kind, source_id, generation, alloc_id))
            {
                continue;
            }
            f(idx, tex);
            if let Some(Some(ring)) = blocks.page_rings.get(idx) {
                for spare in ring.spares() {
                    f(idx, spare);
                }
            }
        }
    }

    /// Uploads or binds block-compressed page `index` into a dedicated GPU block texture (when
    /// supported by `device`) or a software-decoded RGBA8 fallback texture (when unsupported),
    /// adopting an off-UI-thread pre-uploaded texture in O(1) whenever available.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upload_block_page(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut ImageAtlas,
        index: usize,
        meta: BlockPageMeta,
        #[cfg(not(target_arch = "wasm32"))] uploader_key: Option<u64>,
        is_new_append: bool,
        dropped_or_replaced: &mut bool,
    ) -> bool {
        let page_w = images.pages[index].width;
        let page_h = images.pages[index].height;
        if !meta.format.is_valid() || page_w == 0 || page_h == 0 {
            images.clear_page_uploads(index);
            return false;
        }
        let (bw, bh) = meta.format.block_dimensions();
        let phys_page = checked_block_phys_dims(meta.format, page_w, page_h, self.max_texture_dim);
        let phys_base = checked_block_phys_dims(
            meta.format,
            meta.base_size[0],
            meta.base_size[1],
            self.max_texture_dim,
        );
        let format_ok = self.supports_block_format(device, meta.format);
        let native_ok = phys_page.is_some() && format_ok;
        #[cfg(not(target_arch = "wasm32"))] let base_native_ok = phys_base.is_some() && format_ok;
        if native_ok
            && phys_base.is_some_and(|(pbw, pbh)| meta.mip_count > max_mip_level_count(pbw, pbh))
        {
            images.clear_page_uploads(index);
            return false;
        }
        let target_format = block_wgpu_format(meta.format, meta.srgb);
        let multi_mip_ok = native_ok
            && phys_base.is_some_and(|(pbw, pbh)| {
                (meta.base_size[0].is_multiple_of(bw) && meta.base_size[1].is_multiple_of(bh))
                    || meta.mip_count <= 1
                    || all_mip_block_grids_match(meta.base_size, [pbw, pbh], meta.mip_count, bw, bh)
            });

        let key = (meta.source_id, meta.mip_level, meta.generation, meta.gpu_alloc_id);

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dev_key) = uploader_key
            && let Some(handle) = images.page_gpu_handle(index, dev_key)
            && let Ok(uploaded) = handle.downcast::<crate::upload::worker::UploadedImageTexture>()
            && uploaded.device_key == dev_key
            && uploaded.generation == meta.generation
            && uploaded.is_block_native == base_native_ok
            && mip_covers(uploaded.base_mip, uploaded.mip_count, meta.mip_level)
        {
            if uploaded.is_per_mip() {
                if let Some((mip_tex, _)) = uploaded.mip_texture(meta.mip_level)
                    && phys_page == Some((mip_tex.width(), mip_tex.height()))
                    && mip_tex.format() == target_format
                {
                    images.mark_block_page_uploaded(index);
                    if self.bind_worker_per_mip_page(device, images, index, key, mip_tex, is_new_append, dropped_or_replaced) {
                        #[cfg(any(test, feature = "test-hooks"))]
                        crate::upload::worker::note_texture_adopted();
                    }
                    return false;
                }
            } else {
            images.mark_block_page_uploaded(index);
            let Some((bt_tex, view_mip, prior_replaced)) = self.ensure_shared_block_entry(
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
                PageTexKind::Block,
                key,
                bt_tex,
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
        }

        if multi_mip_ok {
            let need_upload = self.uploads.block_images.textures.get(&meta.source_id).is_none_or(|bt| {
                bt.generation != meta.generation
                    || bt.alloc_id != meta.gpu_alloc_id
                    || bt.format != target_format
                    || !mip_covers(bt.base_mip, bt.mip_count, meta.mip_level)
            });
            let (bt_tex, view_mip, prior_replaced) = if need_upload {
                let Some((phys_base_w, phys_base_h)) = phys_base else {
                    images.clear_page_uploads(index);
                    return false;
                };
                if !mip_covers(0, meta.mip_count, meta.mip_level)
                    || meta.mip_count > max_mip_level_count(phys_base_w, phys_base_h)
                {
                    images.clear_page_uploads(index);
                    return false;
                }
                let Some(upload) = images.take_block_upload(index) else {
                    images.request_block_reload(index);
                    return true;
                };
                if !validate_block_upload_mips(
                    &upload, meta.format, phys_base_w, phys_base_h, meta.mip_count, self.max_texture_dim,
                ) {
                    images.clear_page_uploads(index);
                    return false;
                }
                let texture = Self::block_image_texture(device, target_format, phys_base_w, phys_base_h, meta.mip_count);
                for lv in 0..meta.mip_count {
                    if let Some((virt_w, virt_h, bytes)) = upload.level(lv as usize)
                        && let Some((pw, ph, row_bytes, rows)) =
                            checked_block_write_layout(meta.format, virt_w, virt_h, self.max_texture_dim, bytes.len())
                    {
                        #[cfg(any(test, feature = "test-hooks"))]
                        crate::upload::worker::note_texture_write();
                        queue.write_texture(
                            rune_gpu::TexelCopyTextureInfo {
                                texture: &texture, mip_level: lv, origin: rune_gpu::Origin3d::ZERO,
                                aspect: rune_gpu::TextureAspect::All,
                            },
                            bytes,
                            rune_gpu::TexelCopyBufferLayout {
                                offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(rows),
                            },
                            rune_gpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
                        );
                    }
                }
                let uploaded_tex = rune_image::gpu_budget_active().then(|| texture.clone());
                let Some(bound) = self.ensure_shared_block_entry(
                    device, images, index, meta.source_id, meta.mip_level, texture, meta.generation,
                    meta.gpu_alloc_id, target_format, 0, meta.mip_count, false, dropped_or_replaced,
                ) else {
                    images.clear_page_uploads(index);
                    return false;
                };
                if let Some(tex) = uploaded_tex && bound.0 == tex {
                    let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
                    let logical_bytes = crate::residency::texture_logical_bytes(&tex);
                    let control = ManagedHeadTexture::new_control(
                        tex, None, self.device_key.as_u64(), supports_purgeable,
                    );
                    images.attach_budget_head_control(
                        meta.source_id, meta.generation, logical_bytes, control, supports_purgeable,
                    );
                }
                images.finish_block_upload(index, upload);
                bound
            } else {
                images.mark_block_page_uploaded(index);
                let Some(bt) = self.uploads.block_images.textures.get(&meta.source_id) else {
                    return true;
                };
                if !mip_covers(bt.base_mip, bt.mip_count, meta.mip_level) {
                    return false;
                }
                (bt.texture.clone_handle(), meta.mip_level - bt.base_mip, false)
            };
            self.bind_shared_image_page(
                device,
                images,
                index,
                PageTexKind::Block,
                key,
                bt_tex,
                view_mip,
                is_new_append,
                prior_replaced,
                dropped_or_replaced,
            );
            return false;
        }

        if let Some((phys_page_w, phys_page_h)) = phys_page && native_ok {
            let same_binding = self.uploads.block_images.keys[index] == Some(key)
                && self.uploads.block_images.page_kinds[index].is_none()
                && images.pages[index].dirty.is_none()
                && self.images[index].as_ref().is_some_and(|(t, _)| {
                    t.format() == target_format
                        && t.width() == phys_page_w
                        && t.height() == phys_page_h
                        && t.mip_level_count() == 1
                });
            if same_binding {
                return false;
            }
            let Some(upload) = images.take_block_upload(index) else {
                images.request_block_reload(index);
                return true;
            };
            let Some((_, _, bytes)) = upload.level(meta.mip_level as usize) else {
                images.clear_page_uploads(index);
                return false;
            };
            let Some((pw, ph, row_bytes, rows)) =
                checked_block_write_layout(meta.format, page_w, page_h, self.max_texture_dim, bytes.len())
            else {
                images.clear_page_uploads(index);
                return false;
            };
            let replaced = self.unbind_image_page(index, images);
            *dropped_or_replaced |= replaced;
            let texture = Self::block_image_texture(device, target_format, pw, ph, 1);
            #[cfg(any(test, feature = "test-hooks"))]
            crate::upload::worker::note_texture_write();
            queue.write_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: &texture, mip_level: 0, origin: rune_gpu::Origin3d::ZERO,
                    aspect: rune_gpu::TextureAspect::All,
                },
                bytes,
                rune_gpu::TexelCopyBufferLayout {
                    offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(rows),
                },
                rune_gpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            );
            if rune_image::gpu_budget_active() {
                self.attach_owned_mip_head_control(
                    device, images, meta.source_id, meta.generation, meta.mip_level, texture.clone(),
                );
            }
            let bind = Self::image_bind_group_mip(
                device,
                &self.bind_layout,
                &self.globals,
                &self.spatial_buf,
                self.uber.outlines(),
                &self.atlas,
                &texture,
                &self.image_sampler,
                None,
                0,
            );
            self.images[index] = Some((ImageSlotTexture::Owned(texture.into()), bind));
            self.uploads.block_images.mip_levels[index] = 0;
            self.uploads.block_images.keys[index] = Some(key);
            self.uploads.block_images.page_kinds[index] = None;
            images.finish_block_upload(index, upload);
            if is_new_append && !replaced {
                self.layers.bump_image_version_preserving_uvs(index);
            } else {
                self.layers.bump_image_version(index);
            }
            self.layers.sync_uploaded_image_slots(index, images);
            self.layers.invalidate_caches_for_image_page(index);
            self.layers.bump_image_page_content(index);
            return false;
        }

        // Software fallback: device lacks ASTC/BC7 (or test hook disabled it).
        let fallback_format = if meta.srgb {
            rune_gpu::TextureFormat::Rgba8UnormSrgb
        } else {
            rune_gpu::TextureFormat::Rgba8Unorm
        };
        let same_fallback = self.uploads.block_images.keys[index] == Some(key)
            && self.uploads.block_images.page_kinds[index].is_none()
            && images.pages[index].dirty.is_none()
            && self.images[index].as_ref().is_some_and(|(t, _)| {
                t.format() == fallback_format && t.width() == page_w && t.height() == page_h
            });
        if same_fallback {
            return false;
        }
        let Some(upload) = images.take_block_upload(index) else {
            images.request_block_reload(index);
            return true;
        };
        let Some((w, h, rgba)) = upload.decode_level_rgba(meta.mip_level as usize) else {
            images.clear_page_uploads(index);
            return false;
        };
        let Some(bytes_per_row) = checked_rgba_write_layout(w, h, self.max_texture_dim, rgba.len()) else {
            images.clear_page_uploads(index);
            return false;
        };
        let replaced = self.unbind_image_page(index, images);
        *dropped_or_replaced |= replaced;
        let texture = if meta.srgb {
            Self::image_texture(device, w, h)
        } else {
            Self::standalone_image_texture(device, rune_gpu::TextureFormat::Rgba8Unorm, w, h, 1)
        };
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_texture_write();
        queue.write_texture(
            rune_gpu::TexelCopyTextureInfo {
                texture: &texture, mip_level: 0, origin: rune_gpu::Origin3d::ZERO,
                aspect: rune_gpu::TextureAspect::All,
            },
            &rgba,
            rune_gpu::TexelCopyBufferLayout {
                offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: Some(h),
            },
            rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let bind = Self::image_bind_group_mip(
            device,
            &self.bind_layout,
            &self.globals,
            &self.spatial_buf,
            self.uber.outlines(),
            &self.atlas,
            &texture,
            &self.image_sampler,
            None,
            0,
        );
        self.images[index] = Some((ImageSlotTexture::Owned(texture.into()), bind));
        self.uploads.block_images.mip_levels[index] = 0;
        self.uploads.block_images.keys[index] = Some(key);
        self.uploads.block_images.page_kinds[index] = None;
        images.finish_block_upload(index, upload);
        if is_new_append && !replaced {
            self.layers.bump_image_version_preserving_uvs(index);
        } else {
            self.layers.bump_image_version(index);
        }
        self.layers.sync_uploaded_image_slots(index, images);
        self.layers.invalidate_caches_for_image_page(index);
        self.layers.bump_image_page_content(index);
        false
    }
}