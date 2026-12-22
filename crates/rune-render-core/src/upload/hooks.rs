//! Lazy `OnceLock` dispatch tables for full image-atlas GPU upload (`IMAGE_UPLOAD_HOOK`) and
//! block-compressed ASTC/BC7 image upload (`BLOCK_IMAGE_HOOK`).
//!
//! Apps with zero image-bearing elements (`hello-lean`, `launch-floor`) never register
//! `IMAGE_UPLOAD_HOOK` or `BLOCK_IMAGE_HOOK`, so Thin LTO folds both slots to `None` and
//! dead-strips `upload::page_ring`, `upload::tail_pool`, `upload::head_control`,
//! `upload::compressed::standalone`, and `upload::compressed::upload_block_page` while a tiny
//! plain-RGBA shelf fallback still renders color emoji, gradient text, and color icons with zero
//! behavior change.

use std::sync::OnceLock;

use rune_image::pixels::ImageAtlas;
use rune_image::{BlockFormat, BlockPageMeta};

use crate::Renderer;

/// Full image-atlas upload and pruning dispatch table (shared shelf rings, off-thread worker
/// adoption, standalone multi-mip textures, tail pool, and residency accounting).
#[allow(clippy::type_complexity)]
pub(crate) struct ImageUploadHooks {
    pub(crate) upload_images_inner:
        fn(&mut Renderer, &rune_gpu::Device, &rune_gpu::Queue, &mut ImageAtlas, bool),
    pub(crate) prune_images_pages: fn(&mut Renderer, &ImageAtlas, bool) -> bool,
}

#[cfg(not(target_arch = "wasm32"))]
type UploadBlockPageFn = fn(
    &mut Renderer,
    &rune_gpu::Device,
    &rune_gpu::Queue,
    &mut ImageAtlas,
    usize,
    BlockPageMeta,
    Option<u64>,
    bool,
    &mut bool,
) -> bool;

#[cfg(target_arch = "wasm32")]
type UploadBlockPageFn = fn(
    &mut Renderer,
    &rune_gpu::Device,
    &rune_gpu::Queue,
    &mut ImageAtlas,
    usize,
    BlockPageMeta,
    bool,
    &mut bool,
) -> bool;

/// Block-compressed (ASTC LDR / BC7) image upload dispatch table.
#[allow(clippy::type_complexity)]
pub(crate) struct BlockImageHooks {
    pub(crate) upload_block_page: UploadBlockPageFn,
    pub(crate) upload_block_tail_page: fn(
        &mut Renderer,
        &rune_gpu::Device,
        &rune_gpu::Queue,
        &mut ImageAtlas,
        usize,
        BlockFormat,
        bool,
        bool,
        &mut bool,
    ) -> bool,
}

static IMAGE_UPLOAD_HOOK: OnceLock<ImageUploadHooks> = OnceLock::new();
static BLOCK_IMAGE_HOOK: OnceLock<BlockImageHooks> = OnceLock::new();
#[cfg(not(any(test, feature = "test-hooks")))]
static MINIMAL_IMAGE_UPLOAD_HOOK: OnceLock<ImageUploadHooks> = OnceLock::new();

#[cfg(not(any(test, feature = "test-hooks")))]
#[cold]
#[inline(never)]
fn register_minimal_image_upload_cold() {
    MINIMAL_IMAGE_UPLOAD_HOOK
        .set(ImageUploadHooks {
            upload_images_inner: upload_images_minimal,
            prune_images_pages: prune_images_minimal,
        })
        .ok();
}

#[cfg(not(any(test, feature = "test-hooks")))]
#[inline(always)]
fn minimal_image_upload() -> Option<&'static ImageUploadHooks> {
    if let Some(h) = MINIMAL_IMAGE_UPLOAD_HOOK.get() {
        return Some(h);
    }
    if rune_core::render_used::image_used() {
        register_minimal_image_upload_cold();
        return MINIMAL_IMAGE_UPLOAD_HOOK.get();
    }
    None
}

/// Registers the full GPU image-atlas upload and pruning hooks once on first image-element use.
#[inline]
pub fn register_image_upload() {
    rune_core::render_used::mark_image_upload();
    if IMAGE_UPLOAD_HOOK.get().is_some() {
        return;
    }
    register_image_upload_cold();
}

#[cold]
#[inline(never)]
fn register_image_upload_cold() {
    IMAGE_UPLOAD_HOOK
        .set(ImageUploadHooks {
            upload_images_inner: Renderer::upload_images_inner_impl,
            prune_images_pages: Renderer::prune_images_pages_impl,
        })
        .ok();
}

/// Registers the ASTC/BC7 block-compressed image upload hooks (and ensures `IMAGE_UPLOAD_HOOK`
/// is also registered).
#[inline]
pub fn register_block_image() {
    register_image_upload();
    if BLOCK_IMAGE_HOOK.get().is_some() {
        return;
    }
    register_block_image_cold();
}

#[cold]
#[inline(never)]
fn register_block_image_cold() {
    BLOCK_IMAGE_HOOK
        .set(BlockImageHooks {
            upload_block_page: Renderer::upload_block_page,
            upload_block_tail_page: Renderer::upload_block_tail_page,
        })
        .ok();
}

#[inline(always)]
pub(crate) fn image_upload() -> Option<&'static ImageUploadHooks> {
    if let Some(h) = IMAGE_UPLOAD_HOOK.get() {
        return Some(h);
    }
    if rune_core::render_used::block_image_used() || rune_core::render_used::image_upload_used() {
        register_image_upload_cold();
        return IMAGE_UPLOAD_HOOK.get();
    }
    None
}

#[inline(always)]
pub(crate) fn block_image() -> Option<&'static BlockImageHooks> {
    if let Some(h) = BLOCK_IMAGE_HOOK.get() {
        return Some(h);
    }
    if rune_core::render_used::block_image_used() {
        register_block_image_from_latch_cold();
        return BLOCK_IMAGE_HOOK.get();
    }
    None
}

#[cold]
#[inline(never)]
fn register_block_image_from_latch_cold() {
    if IMAGE_UPLOAD_HOOK.get().is_none() {
        register_image_upload_cold();
    }
    if BLOCK_IMAGE_HOOK.get().is_none() {
        register_block_image_cold();
    }
}

/// Test-only inspection of whether `IMAGE_UPLOAD_HOOK` has been registered (including via the
/// `rune_core::render_used::{block_image_used, image_upload_used}` latches).
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub fn image_upload_registered() -> bool {
    image_upload().is_some()
}

/// Test-only inspection of whether `BLOCK_IMAGE_HOOK` has been registered (including via the
/// `rune_core::render_used::block_image_used` latch).
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub fn block_image_registered() -> bool {
    block_image().is_some()
}

/// Routes `Renderer::upload_images_inner`: fast-exits when both atlas and renderer hold zero
/// image pages (or before `image_used()` is latched); otherwise runs `IMAGE_UPLOAD_HOOK` (or the
/// lazily hooked plain-RGBA shelf fallback for color emoji / gradient text / color icons in apps
/// without image-bearing elements).
#[inline]
pub(super) fn upload_images_dispatch(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    images: &mut ImageAtlas,
    retain_cpu: bool,
) {
    if let Some(h) = image_upload() {
        (h.upload_images_inner)(renderer, device, queue, images, retain_cpu);
        return;
    }
    if !rune_core::render_used::image_used() {
        if !(retain_cpu || renderer.uploads.retain_cpu_for_handover) {
            images.release_cpu_pages();
        }
        return renderer.refresh_layer_bindings(device);
    }
    upload_images_unhooked_cold(renderer, device, queue, images, retain_cpu);
}

#[cold]
#[inline(never)]
fn upload_images_unhooked_cold(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    images: &mut ImageAtlas,
    retain_cpu: bool,
) {
    if images.pages.is_empty() && renderer.images.is_empty() {
        let mut scratch = std::mem::take(&mut renderer.uploads.block_images.dirty_scratch);
        images.take_dirty_pages(&mut scratch);
        renderer.uploads.block_images.dirty_scratch = scratch;
        if !(retain_cpu || renderer.uploads.retain_cpu_for_handover) {
            images.release_cpu_pages();
        }
        return renderer.refresh_layer_bindings(device);
    }
    #[cfg(any(test, feature = "test-hooks"))]
    {
        register_block_image();
        if let Some(h) = image_upload() {
            (h.upload_images_inner)(renderer, device, queue, images, retain_cpu);
        }
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    if let Some(h) = minimal_image_upload() {
        (h.upload_images_inner)(renderer, device, queue, images, retain_cpu);
    }
}

/// Routes `Renderer::prune_images` page cleanup once `renderer.images` is non-empty.
#[inline]
pub(super) fn prune_images_dispatch(
    renderer: &mut Renderer,
    images: &ImageAtlas,
    shrunk: bool,
) -> bool {
    if let Some(h) = image_upload() {
        return (h.prune_images_pages)(renderer, images, shrunk);
    }
    #[cfg(any(test, feature = "test-hooks"))]
    {
        register_image_upload();
        if let Some(h) = image_upload() {
            return (h.prune_images_pages)(renderer, images, shrunk);
        }
        false
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        minimal_image_upload().is_some_and(|h| (h.prune_images_pages)(renderer, images, shrunk))
    }
}

/// Dispatches `upload_block_page` through `BLOCK_IMAGE_HOOK`.
#[allow(clippy::too_many_arguments)]
pub(super) fn upload_block_page_dispatch(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    images: &mut ImageAtlas,
    index: usize,
    meta: BlockPageMeta,
    #[cfg(not(target_arch = "wasm32"))] uploader_key: Option<u64>,
    is_new_append: bool,
    dropped_or_replaced: &mut bool,
) -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if block_image().is_none() {
        register_block_image();
    }
    if let Some(h) = block_image() {
        return (h.upload_block_page)(
            renderer,
            device,
            queue,
            images,
            index,
            meta,
            #[cfg(not(target_arch = "wasm32"))]
            uploader_key,
            is_new_append,
            dropped_or_replaced,
        );
    }
    debug_assert!(
        false,
        "block image page uploaded without BLOCK_IMAGE_HOOK registered"
    );
    images.clear_page_uploads(index);
    false
}

/// Dispatches `upload_block_tail_page` through `BLOCK_IMAGE_HOOK`.
#[allow(clippy::too_many_arguments)]
pub(super) fn upload_block_tail_page_dispatch(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    images: &mut ImageAtlas,
    index: usize,
    format: BlockFormat,
    srgb: bool,
    is_new_append: bool,
    dropped_or_replaced: &mut bool,
) -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if block_image().is_none() {
        register_block_image();
    }
    if let Some(h) = block_image() {
        return (h.upload_block_tail_page)(
            renderer,
            device,
            queue,
            images,
            index,
            format,
            srgb,
            is_new_append,
            dropped_or_replaced,
        );
    }
    debug_assert!(
        false,
        "block tail page uploaded without BLOCK_IMAGE_HOOK registered"
    );
    images.clear_page_uploads(index);
    false
}

/// Synchronizes all parallel per-page vectors on `renderer.uploads.block_images` to `new_len`
/// so transitioning from [`upload_images_minimal`] to [`Renderer::upload_images_inner_impl`]
/// never observes ragged vector lengths even when `old_len == new_len`.
#[inline]
pub(super) fn sync_image_page_vectors(renderer: &mut Renderer, new_len: usize) {
    if renderer.images.len() != new_len {
        renderer.images.resize_with(new_len, || None);
        renderer.layers.resize_image_versions(new_len);
    }
    let bi = &mut renderer.uploads.block_images;
    if bi.mip_levels.len() != new_len {
        bi.mip_levels.resize(new_len, 0);
    }
    if bi.keys.len() != new_len {
        bi.keys.resize(new_len, None);
    }
    if bi.page_kinds.len() != new_len {
        bi.page_kinds.resize(new_len, None);
    }
    if bi.page_rings.len() != new_len {
        bi.page_rings.resize_with(new_len, || None);
    }
}

/// Lightweight plain-RGBA shelf upload used when `IMAGE_UPLOAD_HOOK` is unregistered (for example
/// an app that renders color emoji, gradient text, or color icons without image-bearing elements).
/// Keeps `upload::worker`, `page_ring`, `tail_pool`, `head_control`, and `compressed` completely
/// unreferenced so Thin LTO strips them from zero-image binaries.
#[cfg_attr(any(test, feature = "test-hooks"), allow(dead_code))]
fn upload_images_minimal(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    images: &mut ImageAtlas,
    retain_cpu: bool,
) {
    let retain_cpu = retain_cpu || renderer.uploads.retain_cpu_for_handover;
    let staging = renderer.uploads.staging(device, queue);
    let img_gen_before = renderer.layers.page_bindings.image_mutation_gen();
    if staging.lost() != renderer.uploads.lost.1 {
        renderer.uploads.lost.1 = staging.lost();
        renderer.images.clear();
        renderer.uploads.block_images.mip_levels.clear();
        renderer.uploads.block_images.keys.clear();
        renderer.uploads.block_images.page_kinds.clear();
        renderer.uploads.block_images.page_rings.clear();
        renderer.uploads.block_images.retry_pages.clear();
        renderer.uploads.block_images.needs_full_sync = true;
        renderer.layers.clear_images();
        renderer.layers.bump_image_structural_gen_only();
        images.invalidate();
    }

    let atlas_id = images.atlas_id();
    let full_sync_epoch = images.full_sync_epoch();
    let dirty_epoch = images.dirty_epoch();
    let layout_gen = images.layout_gen();
    let old_len = renderer.images.len();
    let new_len = images.pages.len();

    let atlas_switched = renderer
        .uploads
        .block_images
        .last_atlas_id
        .is_some_and(|prev| prev != atlas_id)
        || (renderer.uploads.block_images.last_atlas_id == Some(atlas_id)
            && renderer.uploads.block_images.last_full_sync_epoch != full_sync_epoch);
    let layout_changed = renderer.uploads.block_images.last_atlas_id == Some(atlas_id)
        && renderer.uploads.block_images.last_layout_gen != layout_gen;
    let full_sync = renderer.uploads.block_images.needs_full_sync
        || renderer.uploads.block_images.last_atlas_id != Some(atlas_id)
        || renderer.uploads.block_images.last_full_sync_epoch != full_sync_epoch;

    if !full_sync
        && !layout_changed
        && old_len == new_len
        && renderer.uploads.block_images.last_dirty_epoch == dirty_epoch
        && renderer.uploads.block_images.retry_pages.is_empty()
    {
        if !retain_cpu {
            images.release_cpu_pages();
        }
        return renderer.refresh_layer_bindings(device);
    }

    if atlas_switched || layout_changed {
        renderer.layers.bump_image_structural_gen_only();
    }

    let mut dropped_or_replaced = false;
    if new_len < old_len {
        for index in new_len..old_len {
            if renderer.images[index].take().is_some() {
                renderer.layers.invalidate_caches_for_image_page(index);
                renderer.layers.bump_image_structural_gen_only();
                renderer.layers.bump_image_page_content(index);
                dropped_or_replaced = true;
            }
        }
    }
    sync_image_page_vectors(renderer, new_len);

    let mut to_visit = std::mem::take(&mut renderer.uploads.block_images.dirty_scratch);
    to_visit.clear();
    if full_sync {
        images.take_dirty_pages(&mut to_visit);
        to_visit.clear();
        to_visit.extend(0..new_len);
        renderer.uploads.block_images.retry_pages.clear();
    } else {
        images.take_dirty_pages(&mut to_visit);
        if !renderer.uploads.block_images.retry_pages.is_empty() {
            to_visit.append(&mut renderer.uploads.block_images.retry_pages);
        }
        if new_len > old_len {
            to_visit.extend(old_len..new_len);
        }
        if to_visit.len() > 1 {
            rune_core::sort::sort_usize(&mut to_visit);
            to_visit.dedup();
        }
    }

    let shared_textures = rune_gpu::uses_shared_textures(device);
    let mut next_retry: Vec<usize> = Vec::new();
    let mut shelf_budget = rune_image::pixels::SHELF_UPLOAD_BUDGET_BYTES;
    let mut shelf_deferred_any = false;
    let mut deferred_budgeted = false;
    for &index in &to_visit {
        if index >= new_len {
            continue;
        }
        let (active, width, height) = {
            let page = &images.pages[index];
            debug_assert!(
                page.block_meta().is_none()
                    && page.standalone_meta().is_none()
                    && page.tail_meta().is_none()
                    && page.shared_tail_ref().is_none(),
                "non-shelf image page reached upload_images_minimal without IMAGE_UPLOAD_HOOK registered"
            );
            (page.is_active(), page.width, page.height)
        };
        if !active || width.max(height) > renderer.max_texture_dim {
            if renderer.images[index].take().is_some() {
                renderer.layers.clear_image_version(index);
                renderer.layers.invalidate_caches_for_image_page(index);
                renderer.layers.bump_image_page_content(index);
                dropped_or_replaced = true;
            }
            images.clear_page_uploads(index);
            continue;
        }
        let is_new_append = index >= old_len;
        let recreated = renderer.images[index].as_ref().is_none_or(|(t, _)| {
            t.width() != width
                || t.height() != height
                || t.format() != rune_gpu::TextureFormat::Rgba8UnormSrgb
        });
        let mut force_full = recreated || images.pages[index].needs_upload_retry();
        if recreated {
            let prev = renderer.images[index].take();
            dropped_or_replaced |= prev.is_some();
            let is_append_only_grow = prev.as_ref().is_some_and(|(old, _)| {
                old.width() == width
                    && height > old.height()
                    && old.format() == rune_gpu::TextureFormat::Rgba8UnormSrgb
            }) && images.can_copy_rows_on_grow(index);
            let texture = Renderer::image_texture(device, width, height);
            if shared_textures {
                rune_gpu::init_shared_texture_zero(&texture);
            }
            if let Some((old, _)) = &prev
                && is_append_only_grow
                && (staging.try_copy_texture_rows(old, &texture, old.height())
                    || (shared_textures
                        && rune_gpu::copy_shared_texture_rect(
                            old,
                            &texture,
                            0,
                            0,
                            old.width(),
                            old.height(),
                        )))
            {
                force_full = false;
            }
            let bind = Renderer::image_bind_group(
                device,
                &renderer.bind_layout,
                &renderer.globals,
                &renderer.spatial_buf,
                renderer.uber.outlines(),
                &renderer.atlas,
                &texture,
                &renderer.image_sampler,
                None,
            );
            renderer.images[index] = Some((super::ImageSlotTexture::Owned(texture.into()), bind));
            images.retire_all_page_frees(index);
            renderer.uploads.block_images.mip_levels[index] = 0;
            renderer.uploads.block_images.keys[index] = None;
            renderer.uploads.block_images.page_kinds[index] = None;
            if is_new_append || is_append_only_grow {
                renderer.layers.bump_image_version_preserving_uvs(index);
            } else {
                renderer.layers.bump_image_version(index);
            }
        }
        let texture = &renderer.images[index].as_ref().unwrap().0;
        let can_disjoint =
            shared_textures && (recreated || rune_gpu::is_shared_texture_idle(texture));
        let mut rects = super::images::UploadedRects::new(recreated || force_full);
        deferred_budgeted |= images.drain_page_uploads_budgeted(
            index,
            force_full,
            &mut shelf_budget,
            &mut shelf_deferred_any,
            |x, y, w, h, bytes| {
                rects.record([x, y, w, h]);
                if can_disjoint
                    && rune_gpu::write_shared_texture_disjoint(
                        texture,
                        0,
                        rune_gpu::Origin3d { x, y, z: 0 },
                        bytes,
                        rune_gpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(w * 4),
                            rows_per_image: Some(h),
                        },
                        rune_gpu::Extent3d {
                            width: w,
                            height: h,
                            depth_or_array_layers: 1,
                        },
                    )
                {
                    return;
                }
                staging.write_texture_rect(texture, x, y, w, h, bytes);
            },
        );
        if images.page_needs_upload_retry(index) {
            next_retry.push(index);
        }
        if recreated || rects.any() {
            renderer.layers.sync_uploaded_image_slots(index, images);
            rects.invalidate_caches(&mut renderer.layers, index);
            renderer.layers.bump_image_page_content(index);
            if let Some(blur) = &mut renderer.backdrop_blur {
                blur.invalidate_prefix_sig();
            }
        }
    }
    to_visit.clear();
    renderer.uploads.block_images.dirty_scratch = to_visit;
    renderer.uploads.block_images.retry_pages = next_retry;
    if deferred_budgeted && let Some(wake) = &renderer.frame_wake {
        wake.notify();
    }
    renderer.uploads.block_images.last_atlas_id = Some(atlas_id);
    renderer.uploads.block_images.last_full_sync_epoch = images.full_sync_epoch();
    renderer.uploads.block_images.last_dirty_epoch = images.dirty_epoch();
    renderer.uploads.block_images.last_layout_gen = images.layout_gen();
    renderer.uploads.block_images.needs_full_sync = false;

    if !retain_cpu {
        images.release_cpu_pages();
    }
    if renderer.layers.page_bindings.image_mutation_gen() != img_gen_before
        && let Some(blur) = &mut renderer.backdrop_blur
    {
        blur.invalidate_prefix_sig();
    }
    if dropped_or_replaced {
        renderer.layers.prune_stale_image_bindings();
    }
    renderer.refresh_layer_bindings(device);
}

/// Lightweight plain-RGBA shelf pruning companion to [`upload_images_minimal`].
#[cfg_attr(any(test, feature = "test-hooks"), allow(dead_code))]
fn prune_images_minimal(renderer: &mut Renderer, images: &ImageAtlas, shrunk: bool) -> bool {
    let mut dropped = false;
    let mut changed = renderer.images.len() > images.pages.len();
    if changed {
        for index in images.pages.len()..renderer.images.len() {
            dropped |= renderer.images[index].take().is_some();
        }
        renderer.images.truncate(images.pages.len());
        renderer
            .uploads
            .block_images
            .mip_levels
            .truncate(images.pages.len());
        renderer
            .uploads
            .block_images
            .keys
            .truncate(images.pages.len());
        renderer
            .uploads
            .block_images
            .page_kinds
            .truncate(images.pages.len());
        renderer
            .uploads
            .block_images
            .page_rings
            .truncate(images.pages.len());
        renderer.layers.resize_image_versions(images.pages.len());
    }
    for index in 0..renderer.images.len() {
        let page = &images.pages[index];
        let mismatch = !page.is_active()
            || renderer.images[index]
                .as_ref()
                .is_some_and(|(t, _)| t.width() != page.width || t.height() != page.height);
        if mismatch && renderer.images[index].take().is_some() {
            renderer.layers.clear_image_version(index);
            dropped = true;
            changed = true;
        }
    }
    if changed {
        renderer.uploads.block_images.needs_full_sync = true;
        renderer.layers.prune_stale_image_bindings();
        renderer.layers.bump_image_structural_gen();
        if let Some(blur) = &mut renderer.backdrop_blur {
            blur.invalidate_prefix_sig();
        }
    }
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    if changed || shrunk {
        renderer.report_pools();
    }
    #[cfg(not(all(feature = "alloc-sites", not(target_arch = "wasm32"))))]
    let _ = shrunk;
    dropped
}

#[cfg(test)]
mod tests {
    #[cfg(not(target_arch = "wasm32"))]
    mod native {
        use super::super::{prune_images_minimal, register_image_upload, upload_images_minimal};
        use crate::{ImageAtlas, OFFSCREEN_FORMAT, Renderer};

        fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
            let instance =
                rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
            if let Ok(adapter) = rune_core::task::block_on(
                instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
            ) && let Ok(pair) = rune_core::task::block_on(
                adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
            ) {
                return Some(pair);
            }
            #[cfg(feature = "test-gpu-noop")]
            {
                let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
                descriptor.backends = rune_gpu::Backends::NOOP;
                descriptor.backend_options.noop.enable = true;
                let instance = rune_gpu::Instance::new(descriptor);
                let adapter = rune_core::task::block_on(
                    instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
                )
                .ok()?;
                rune_core::task::block_on(
                    adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
                )
                .ok()
            }
            #[cfg(not(feature = "test-gpu-noop"))]
            {
                None
            }
        }

        #[test]
        fn emoji_minimal_upload_then_full_hook_on_same_page_count_never_panics() {
            let Some((device, queue)) = test_device_and_queue() else {
                return;
            };
            let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
            let mut images = ImageAtlas::default();

            // 1. Simulate a color-emoji frame running through `upload_images_minimal` before
            //    `IMAGE_UPLOAD_HOOK` is registered (creates page 0).
            let emoji = rune_image::Pixels::from_rgba(32, 32, vec![255u8; 32 * 32 * 4]);
            assert!(images.place(&emoji, [32.0, 32.0]).is_some());
            assert_eq!(images.pages.len(), 1);
            upload_images_minimal(&mut renderer, &device, &queue, &mut images, false);
            assert!(renderer.has_images());

            // Also simulate ragged pre-existing parallel vectors to exercise `sync_image_page_vectors`
            // directly inside `upload_images_inner_impl` when `old_len == new_len == 1`.
            renderer.uploads.block_images.keys.clear();
            renderer.uploads.block_images.page_kinds.clear();
            renderer.uploads.block_images.page_rings.clear();

            // 2. Register the full hook and place a second image on the SAME page count (len == 1).
            register_image_upload();
            let photo = rune_image::Pixels::from_rgba(48, 48, vec![128u8; 48 * 48 * 4]);
            assert!(images.place(&photo, [48.0, 48.0]).is_some());
            assert_eq!(images.pages.len(), 1);
            renderer.upload_images(&device, &queue, &mut images);

            assert_eq!(renderer.images.len(), 1);
            assert_eq!(renderer.uploads.block_images.mip_levels.len(), 1);
            assert_eq!(renderer.uploads.block_images.keys.len(), 1);
            assert_eq!(renderer.uploads.block_images.page_kinds.len(), 1);
            assert_eq!(renderer.uploads.block_images.page_rings.len(), 1);
            assert!(renderer.has_images());

            // 3. Exercise `prune_images_minimal` cleanly on the same renderer/atlas.
            assert!(!prune_images_minimal(&mut renderer, &images, false));
        }
    }
}
