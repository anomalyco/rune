//! Off-UI-thread GPU texture creation, zero-blit Apple Silicon `replaceRegion` uploads, and
//! batched shared-`CommandEncoder` uploads for non-Shared backends (`ImageUploadWorker`).

use std::sync::Arc;

use rune_image::{BlockFormat, GpuImageUploader, GpuUploadPayload};

use super::{ImageUploadWorker, UploadedImageTexture};
use crate::Renderer;
use crate::upload::compressed::{all_mip_block_grids_match, block_wgpu_format};
use crate::upload::head_control::{
    checked_block_phys_dims, checked_block_write_layout, checked_rgba_write_layout,
    max_mip_level_count,
};
use crate::upload::tail_pool::validate_block_fallback_source;

/// Validates a head-upload plan before invoking `ensure_tail` for a budgeted upload so an invalid
/// head never allocates or publishes an orphaned shared tail.
#[inline]
pub(super) fn run_validated_head_before_tail<T>(
    need_tail: bool,
    validate_head: impl FnOnce() -> Option<T>,
    ensure_tail: impl FnOnce(),
) -> Option<T> {
    let plan = validate_head()?;
    if need_tail {
        ensure_tail();
    }
    Some(plan)
}

/// Ensures the shared tail and releases `gpu_only` CPU bytes for a validated tail-only budgeted
/// payload (`effective_mips == 0`) before cancelling the head upload slot.
pub(super) fn finish_tail_only_payload(
    worker: &ImageUploadWorker,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    device_key: u64,
    payload: &GpuUploadPayload,
    budgeted: bool,
) {
    if budgeted && (payload.has_live_tail(device_key) || worker.ensure_tail(device, queue, payload))
    {
        payload.release_gpu_only_cpu();
    }
    payload.cancel(device_key);
}

/// Expected mip dimensions `(width, height)` for `level` of a `base_w × base_h` texture.
#[inline]
pub(super) fn expected_mip_dims(base_w: u32, base_h: u32, level: u32) -> (u32, u32) {
    (base_w.checked_shr(level).unwrap_or(0).max(1), base_h.checked_shr(level).unwrap_or(0).max(1))
}

/// Validates that `mip_count` is positive and fits within the mip chain of `base_w × base_h`
/// bounded by `max_dim`.
#[inline]
pub(super) fn validate_rgba_mip_chain_header(
    base_w: u32,
    base_h: u32,
    mip_count: u32,
    max_dim: u32,
) -> bool {
    base_w > 0
        && base_h > 0
        && base_w.max(base_h) <= max_dim
        && mip_count > 0
        && mip_count <= max_mip_level_count(base_w, base_h)
}

/// Validates a single RGBA8 mip level `lv` against `(base_w, base_h)` and `max_dim`, returning
/// its checked `bytes_per_row`.
#[inline]
pub(super) fn validate_rgba_mip_level(
    base_w: u32,
    base_h: u32,
    lv: u32,
    w: u32,
    h: u32,
    max_dim: u32,
    bytes_len: usize,
) -> Option<u32> {
    if (w, h) != expected_mip_dims(base_w, base_h, lv) {
        return None;
    }
    checked_rgba_write_layout(w, h, max_dim, bytes_len)
}

/// Pre-validates every RGBA8 mip level `0..gpu_mips` before creating a GPU texture, returning
/// `(mip_level, width, height, bytes_per_row, bytes)` for each level.
pub(super) fn plan_rgba_levels<'a>(
    base_w: u32,
    base_h: u32,
    gpu_mips: u32,
    max_dim: u32,
    mut get_level: impl FnMut(u32) -> Option<(u32, u32, &'a [u8])>,
) -> Option<Vec<(u32, u32, u32, u32, &'a [u8])>> {
    if !validate_rgba_mip_chain_header(base_w, base_h, gpu_mips, max_dim) {
        return None;
    }
    let mut levels = Vec::with_capacity(gpu_mips as usize);
    for lv in 0..gpu_mips {
        let (w, h, bytes) = get_level(lv)?;
        let bpr = validate_rgba_mip_level(base_w, base_h, lv, w, h, max_dim, bytes.len())?;
        levels.push((lv, w, h, bpr, bytes));
    }
    Some(levels)
}

/// Validates a single native block-compressed mip level `lv` against physical base dimensions
/// `(phys_base_w, phys_base_h)` and `max_dim`, returning
/// `(phys_w, phys_h, bytes_per_row, rows_per_image)`.
#[inline]
pub(super) fn validate_block_mip_level(
    format: BlockFormat,
    phys_base_w: u32,
    phys_base_h: u32,
    lv: u32,
    virt_w: u32,
    virt_h: u32,
    max_dim: u32,
    bytes_len: usize,
) -> Option<(u32, u32, u32, u32)> {
    let (pw, ph, row_bytes, rows) =
        checked_block_write_layout(format, virt_w, virt_h, max_dim, bytes_len)?;
    let (mip_w, mip_h) = expected_mip_dims(phys_base_w, phys_base_h, lv);
    (checked_block_phys_dims(format, mip_w, mip_h, max_dim) == Some((pw, ph)))
        .then_some((pw, ph, row_bytes, rows))
}

/// Pre-validates every native block-compressed mip level `0..mip_count` against block-aligned
/// physical base dimensions `(phys_base_w, phys_base_h)` before creating a GPU texture, returning
/// `(mip_level, phys_w, phys_h, bytes_per_row, rows_per_image, bytes)` for each level.
pub(super) fn plan_block_levels<'a>(
    format: BlockFormat,
    phys_base_w: u32,
    phys_base_h: u32,
    mip_count: u32,
    max_dim: u32,
    mut get_level: impl FnMut(u32) -> Option<(u32, u32, &'a [u8])>,
) -> Option<Vec<(u32, u32, u32, u32, u32, &'a [u8])>> {
    if !format.is_valid()
        || checked_block_phys_dims(format, phys_base_w, phys_base_h, max_dim)
            != Some((phys_base_w, phys_base_h))
        || mip_count == 0
        || mip_count > max_mip_level_count(phys_base_w, phys_base_h)
    {
        return None;
    }
    let mut levels = Vec::with_capacity(mip_count as usize);
    for lv in 0..mip_count {
        let (virt_w, virt_h, bytes) = get_level(lv)?;
        let (pw, ph, row_bytes, rows) = validate_block_mip_level(
            format,
            phys_base_w,
            phys_base_h,
            lv,
            virt_w,
            virt_h,
            max_dim,
            bytes.len(),
        )?;
        levels.push((lv, pw, ph, row_bytes, rows, bytes));
    }
    Some(levels)
}

/// Whether a native block-compressed payload that cannot use a single multi-mip texture should be
/// uploaded as separate 1-mip native block textures (`true`) rather than falling back to RGBA8.
///
/// Requires `phys_base_w.max(phys_base_h) <= max_dim` so non-block-aligned textures whose rounded
/// base mip overflows `max_texture_dimension_2d` (e.g. `8192×120` ASTC 6×6 → `8196×120` at 8192)
/// take the RGBA8 fallback instead of skipping mip 0 or cancelling single-mip images.
#[inline]
pub(super) fn should_use_per_mip_block(
    native_ok: bool,
    multi_mip_ok: bool,
    phys_base_w: u32,
    phys_base_h: u32,
    max_dim: u32,
) -> bool {
    native_ok && !multi_mip_ok && phys_base_w.max(phys_base_h) <= max_dim
}

/// Pre-validates all per-mip native block-compressed levels `0..mip_count` against virtual base
/// dimensions `(base_w, base_h)` and `max_dim` without skipping oversized leading levels.
///
/// Returns `(mip_level, phys_w, phys_h, bytes_per_row, rows_per_image, bytes)` for each level.
pub(super) fn plan_per_mip_block_levels<'a>(
    format: BlockFormat,
    base_w: u32,
    base_h: u32,
    mip_count: u32,
    max_dim: u32,
    mut get_level: impl FnMut(u32) -> Option<(u32, u32, &'a [u8])>,
) -> Option<Vec<(u32, u32, u32, u32, u32, &'a [u8])>> {
    if !format.is_valid()
        || base_w == 0
        || base_h == 0
        || mip_count == 0
        || mip_count > max_mip_level_count(base_w, base_h)
        || checked_block_phys_dims(format, base_w, base_h, max_dim).is_none()
    {
        return None;
    }
    let mut levels = Vec::with_capacity(mip_count as usize);
    for lv in 0..mip_count {
        let (virt_w, virt_h, bytes) = get_level(lv)?;
        if (virt_w, virt_h) != expected_mip_dims(base_w, base_h, lv) {
            return None;
        }
        let (pw, ph, row_bytes, rows) =
            checked_block_write_layout(format, virt_w, virt_h, max_dim, bytes.len())?;
        levels.push((lv, pw, ph, row_bytes, rows, bytes));
    }
    Some(levels)
}

/// Computes `(mid_row, split_byte)` for splitting a tightly packed RGBA8 mip in half for the
/// test-only half-write hook, returning `None` on overflow or insufficient bytes.
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(super) fn checked_rgba_half_split(w: u32, h: u32, bytes_len: usize) -> Option<(u32, usize)> {
    if h < 2 {
        return None;
    }
    let row_bytes = checked_rgba_write_layout(w, h, u32::MAX, bytes_len)?;
    let mid = h / 2;
    let split = usize::try_from(row_bytes).ok()?.checked_mul(usize::try_from(mid).ok()?)?;
    (split <= bytes_len).then_some((mid, split))
}

/// Uploads a batch of queued `GpuUploadPayload`s off the UI thread.
///
/// - On physical Apple Silicon native Metal (`uses_shared_textures == true`), every head and tail
///   texture uses `MTLStorageMode::Shared` and lands via direct `replaceRegion` with zero
///   `MTLBlitCommandEncoder`s and zero staging buffers.
/// - On all other backends (DX12, Vulkan, wgpu Metal, Intel/paravirtual Metal), multiple images'
///   mip uploads are packed into a single staging buffer and recorded into ONE shared
///   `CommandEncoder` per batch flush instead of opening an encoder per texture/mip (#6505).
pub(super) fn upload_batch(
    worker: &ImageUploadWorker,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    batch: &[GpuUploadPayload],
) {
    if batch.is_empty() {
        return;
    }
    if rune_gpu::uses_shared_textures(device) || any_half_write_hook(worker.device_key(), batch) {
        for payload in batch {
            if !worker.is_live() || !payload.is_alive() {
                payload.cancel(worker.device_key());
                continue;
            }
            upload_payload(worker, device, queue, payload);
        }
        return;
    }
    super::batch::upload_batch_shared_encoder(worker, device, queue, batch);
}

#[cfg(any(test, feature = "test-hooks"))]
fn any_half_write_hook(device_key: u64, batch: &[GpuUploadPayload]) -> bool {
    batch
        .iter()
        .any(|p| super::lookup_half_write_hook(device_key, p.id).is_some())
}

#[cfg(not(any(test, feature = "test-hooks")))]
#[inline]
fn any_half_write_hook(_device_key: u64, _batch: &[GpuUploadPayload]) -> bool {
    false
}

pub(super) fn upload_payload(
    worker: &ImageUploadWorker,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    payload: &GpuUploadPayload,
) {
    let device_key = worker.device_key();
    if let Some(level) = payload.target_tail_level {
        if worker.ensure_tail_level(device, queue, payload, level) {
            payload.notify_tail_published();
        } else {
            payload.cancel(device_key);
        }
        return;
    }
    let budgeted = rune_image::gpu_budget_active();
    if payload.is_blocks() {
        upload_block_payload(worker, device, queue, payload, budgeted);
        return;
    }
    let total_mips = payload.mip_count();
    let base_size = payload.size();
    if total_mips == 0
        || base_size[0] == 0
        || base_size[1] == 0
        || total_mips > max_mip_level_count(base_size[0], base_size[1]) as usize
    {
        payload.cancel(device_key);
        return;
    }
    let effective_mips = if budgeted {
        rune_image::head_mip_count(base_size, total_mips)
    } else {
        total_mips
    };
    if effective_mips == 0 {
        finish_tail_only_payload(worker, device, queue, device_key, payload, budgeted);
        return;
    }
    let max_dim = worker.max_texture_dim();
    let mut base_mip = 0usize;
    let mut base_dims = (0u32, 0u32);
    while base_mip < effective_mips {
        if let Some((w, h, _)) = payload.rgba_mip(base_mip)
            && w > 0
            && h > 0
            && w.max(h) <= max_dim
        {
            base_dims = (w, h);
            break;
        }
        base_mip += 1;
    }
    if base_dims.0 == 0 || base_dims.1 == 0 {
        payload.cancel(device_key);
        return;
    }
    let (Some(gpu_mips), Some(base_mip_u32)) =
        (u32::try_from(effective_mips - base_mip).ok(), u32::try_from(base_mip).ok())
    else {
        payload.cancel(device_key);
        return;
    };
    let Some(levels) = run_validated_head_before_tail(
        budgeted && !payload.has_live_tail(device_key),
        || {
            plan_rgba_levels(base_dims.0, base_dims.1, gpu_mips, max_dim, |lv| {
                if !worker.is_live() || !payload.is_alive() {
                    return None;
                }
                payload.rgba_mip(base_mip + lv as usize)
            })
        },
        || {
            let _ = worker.ensure_tail(device, queue, payload);
        },
    ) else {
        payload.cancel(device_key);
        return;
    };
    let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    let texture =
        Renderer::standalone_image_texture(device, format, base_dims.0, base_dims.1, gpu_mips);
    for (lv, w, h, bpr, bytes) in levels {
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            return;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        let hook = if lv == 0 && h >= 2 {
            super::lookup_half_write_hook(device_key, payload.id)
        } else {
            None
        };
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = hook {
            let Some((mid, split)) = checked_rgba_half_split(w, h, bytes.len()) else {
                payload.cancel(device_key);
                return;
            };
            write_rgba_region(queue, &texture, lv, 0, w, mid, bpr, &bytes[..split]);
            hook();
            if !worker.is_live() || !payload.is_alive() {
                payload.cancel(device_key);
                return;
            }
            write_rgba_region(queue, &texture, lv, mid, w, h - mid, bpr, &bytes[split..]);
            continue;
        }
        write_rgba_region(queue, &texture, lv, 0, w, h, bpr, bytes);
    }
    if !worker.is_live() || !payload.is_alive() {
        payload.cancel(device_key);
        return;
    }
    let logical_bytes = crate::residency::texture_logical_bytes(&texture);
    let budget_head = budgeted.then(|| {
        let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
        let control = crate::upload::head_control::ManagedHeadTexture::new_control(
            texture.clone(),
            Some(payload.slot_weak()),
            device_key,
            supports_purgeable,
        );
        (logical_bytes, control, supports_purgeable)
    });
    let uploaded = Arc::new(UploadedImageTexture {
        texture,
        per_mip: Vec::new(),
        device_key,
        generation: payload.generation,
        format,
        base_mip: base_mip_u32,
        mip_count: gpu_mips,
        is_block_native: false,
    });
    if let Some(slot) =
        payload.publish_with_budget(device_key, worker.alive_weak(), uploaded, budget_head)
    {
        worker.record_resident(slot, logical_bytes);
    }
}

#[allow(clippy::too_many_arguments)]
fn write_rgba_region(
    queue: &rune_gpu::Queue,
    texture: &rune_gpu::Texture,
    mip_level: u32,
    y: u32,
    width: u32,
    height: u32,
    bytes_per_row: u32,
    bytes: &[u8],
) {
    #[cfg(any(test, feature = "test-hooks"))]
    super::note_texture_write();
    queue.write_texture(
        rune_gpu::TexelCopyTextureInfo {
            texture,
            mip_level,
            origin: rune_gpu::Origin3d { x: 0, y, z: 0 },
            aspect: rune_gpu::TextureAspect::All,
        },
        bytes,
        rune_gpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: Some(height),
        },
        rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
}

fn upload_block_payload(
    worker: &ImageUploadWorker,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    payload: &GpuUploadPayload,
    budgeted: bool,
) {
    let device_key = worker.device_key();
    let max_dim = worker.max_texture_dim();
    let Some(info) = payload.block_info() else {
        payload.cancel(device_key);
        return;
    };
    if !info.format.is_valid() {
        payload.cancel(device_key);
        return;
    }
    let Some((phys_base_w, phys_base_h)) =
        checked_block_phys_dims(info.format, info.base_size[0], info.base_size[1], u32::MAX)
    else {
        payload.cancel(device_key);
        return;
    };
    if info.mip_count == 0 || info.mip_count > max_mip_level_count(phys_base_w, phys_base_h) {
        payload.cancel(device_key);
        return;
    }
    let (bw, bh) = info.format.block_dimensions();
    let native_ok = crate::upload::compressed::supports_block_format_with(
        device,
        super::worker_disabled_compression_features(device_key),
        info.format,
    );
    let target_format = block_wgpu_format(info.format, info.srgb);
    let effective_mips = if budgeted {
        rune_image::head_mip_count(info.base_size, info.mip_count as usize) as u32
    } else {
        info.mip_count
    };
    if effective_mips == 0 {
        finish_tail_only_payload(worker, device, queue, device_key, payload, budgeted);
        return;
    }
    let multi_mip_ok = native_ok
        && phys_base_w.max(phys_base_h) <= max_dim
        && ((info.base_size[0].is_multiple_of(bw) && info.base_size[1].is_multiple_of(bh))
            || effective_mips <= 1
            || all_mip_block_grids_match(
                info.base_size,
                [phys_base_w, phys_base_h],
                effective_mips,
                bw,
                bh,
            ));
    if multi_mip_ok {
        let Some(levels) = run_validated_head_before_tail(
            budgeted && !payload.has_live_tail(device_key),
            || {
                plan_block_levels(
                    info.format,
                    phys_base_w,
                    phys_base_h,
                    effective_mips,
                    max_dim,
                    |lv| {
                        if !worker.is_live() || !payload.is_alive() {
                            return None;
                        }
                        payload.block_level(lv as usize)
                    },
                )
            },
            || {
                let _ = worker.ensure_tail(device, queue, payload);
            },
        ) else {
            payload.cancel(device_key);
            return;
        };
        let texture = Renderer::block_image_texture(
            device,
            target_format,
            phys_base_w,
            phys_base_h,
            effective_mips,
        );
        for (lv, pw, ph, row_bytes, rows, bytes) in levels {
            if !worker.is_live() || !payload.is_alive() {
                payload.cancel(device_key);
                return;
            }
            #[cfg(any(test, feature = "test-hooks"))]
            super::note_texture_write();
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
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(rows),
                },
                rune_gpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            );
        }
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            return;
        }
        let logical_bytes = crate::residency::texture_logical_bytes(&texture);
        let budget_head = budgeted.then(|| {
            let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
            let control = crate::upload::head_control::ManagedHeadTexture::new_control(
                texture.clone(),
                Some(payload.slot_weak()),
                device_key,
                supports_purgeable,
            );
            (logical_bytes, control, supports_purgeable)
        });
        let uploaded = Arc::new(UploadedImageTexture {
            texture,
            per_mip: Vec::new(),
            device_key,
            generation: payload.generation,
            format: target_format,
            base_mip: 0,
            mip_count: effective_mips,
            is_block_native: true,
        });
        if let Some(slot) =
            payload.publish_with_budget(device_key, worker.alive_weak(), uploaded, budget_head)
        {
            worker.record_resident(slot, logical_bytes);
        }
        return;
    }

    if should_use_per_mip_block(native_ok, multi_mip_ok, phys_base_w, phys_base_h, max_dim) {
        let Some(levels) = run_validated_head_before_tail(
            budgeted && !payload.has_live_tail(device_key),
            || {
                plan_per_mip_block_levels(
                    info.format,
                    info.base_size[0],
                    info.base_size[1],
                    effective_mips,
                    max_dim,
                    |lv| {
                        if !worker.is_live() || !payload.is_alive() {
                            return None;
                        }
                        payload.block_level(lv as usize)
                    },
                )
            },
            || {
                let _tail_ok = worker.ensure_tail(device, queue, payload);
            },
        ) else {
            payload.cancel(device_key);
            return;
        };
        let supports_purgeable = budgeted && rune_gpu::supports_purgeable_textures(device);
        let group = budgeted.then(|| {
            crate::upload::head_control::OwnedMipGroupControl::new_with_slot(
                supports_purgeable,
                Some(payload.slot_weak()),
                device_key,
            )
        });
        let mut per_mip = Vec::with_capacity(levels.len());
        let mut logical_bytes = 0u64;
        for (lv, pw, ph, row_bytes, rows, bytes) in levels {
            if !worker.is_live() || !payload.is_alive() {
                payload.cancel(device_key);
                return;
            }
            let texture = Renderer::block_image_texture(device, target_format, pw, ph, 1);
            #[cfg(any(test, feature = "test-hooks"))]
            super::note_texture_write();
            queue.write_texture(
                rune_gpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: 0,
                    origin: rune_gpu::Origin3d::ZERO,
                    aspect: rune_gpu::TextureAspect::All,
                },
                bytes,
                rune_gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(rows),
                },
                rune_gpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            );
            let mip_bytes = crate::residency::texture_logical_bytes(&texture);
            logical_bytes = if let Some(ref g) = group {
                g.upsert_mip(lv, texture.clone(), mip_bytes)
            } else {
                logical_bytes.saturating_add(mip_bytes)
            };
            per_mip.push((lv, texture));
        }
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            return;
        }
        let first_tex = per_mip[0].1.clone();
        let gpu_mips = per_mip.len() as u32;
        let budget_head = group.map(|g| {
            let control: Arc<dyn rune_image::GpuHeadControl> =
                crate::upload::head_control::OwnedMipGroupLease::new(g);
            (logical_bytes, control, supports_purgeable)
        });
        let uploaded = Arc::new(UploadedImageTexture {
            texture: first_tex,
            per_mip,
            device_key,
            generation: payload.generation,
            format: target_format,
            base_mip: 0,
            mip_count: gpu_mips,
            is_block_native: true,
        });
        if let Some(slot) =
            payload.publish_with_budget(device_key, worker.alive_weak(), uploaded, budget_head)
        {
            worker.record_resident(slot, logical_bytes);
        }
        return;
    }

    let mut base_mip = 0usize;
    let total_mips = effective_mips as usize;
    let mut decoded_levels: Vec<(u32, u32, u32, Vec<u8>)> = Vec::new();
    for lv in 0..total_mips {
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            return;
        }
        let Some((src_w, src_h, src_bytes)) = payload.block_level(lv) else {
            payload.cancel(device_key);
            return;
        };
        if decoded_levels.is_empty() && (src_w == 0 || src_h == 0 || src_w.max(src_h) > max_dim) {
            base_mip = lv + 1;
            continue;
        }
        if !validate_block_fallback_source(info.format, src_w, src_h, max_dim, src_bytes.len()) {
            payload.cancel(device_key);
            return;
        }
        let Some((w, h, rgba)) = payload.decode_block_level_rgba(lv) else {
            payload.cancel(device_key);
            return;
        };
        if (w, h) != (src_w, src_h) {
            payload.cancel(device_key);
            return;
        }
        let (bw0, bh0) = match decoded_levels.first() {
            None => {
                let remaining = (total_mips - lv) as u32;
                if !validate_rgba_mip_chain_header(w, h, remaining, max_dim) {
                    payload.cancel(device_key);
                    return;
                }
                base_mip = lv;
                (w, h)
            }
            Some(&(fw, fh, _, _)) => (fw, fh),
        };
        let rel_lv = decoded_levels.len() as u32;
        let Some(bpr) = validate_rgba_mip_level(bw0, bh0, rel_lv, w, h, max_dim, rgba.len()) else {
            payload.cancel(device_key);
            return;
        };
        decoded_levels.push((w, h, bpr, rgba));
    }
    let Some(((bw0, bh0), gpu_mips, base_mip_u32)) = run_validated_head_before_tail(
        budgeted && !payload.has_live_tail(device_key),
        || {
            let &(bw0, bh0, _, _) = decoded_levels.first()?;
            let gpu_mips = u32::try_from(decoded_levels.len()).ok()?;
            let base_mip_u32 = u32::try_from(base_mip).ok()?;
            validate_rgba_mip_chain_header(bw0, bh0, gpu_mips, max_dim)
                .then_some(((bw0, bh0), gpu_mips, base_mip_u32))
        },
        || {
            let _ = worker.ensure_tail(device, queue, payload);
        },
    ) else {
        payload.cancel(device_key);
        return;
    };
    let fallback_format = if info.srgb {
        rune_gpu::TextureFormat::Rgba8UnormSrgb
    } else {
        rune_gpu::TextureFormat::Rgba8Unorm
    };
    let texture = Renderer::standalone_image_texture(device, fallback_format, bw0, bh0, gpu_mips);
    for (i, (w, h, bpr, rgba)) in decoded_levels.iter().enumerate() {
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            return;
        }
        write_rgba_region(queue, &texture, i as u32, 0, *w, *h, *bpr, rgba);
    }
    let logical_bytes = crate::residency::texture_logical_bytes(&texture);
    let budget_head = budgeted.then(|| {
        let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
        let control = crate::upload::head_control::ManagedHeadTexture::new_control(
            texture.clone(),
            Some(payload.slot_weak()),
            device_key,
            supports_purgeable,
        );
        (logical_bytes, control, supports_purgeable)
    });
    let uploaded = Arc::new(UploadedImageTexture {
        texture,
        per_mip: Vec::new(),
        device_key,
        generation: payload.generation,
        format: fallback_format,
        base_mip: base_mip_u32,
        mip_count: gpu_mips,
        is_block_native: false,
    });
    if let Some(slot) =
        payload.publish_with_budget(device_key, worker.alive_weak(), uploaded, budget_head)
    {
        worker.record_resident(slot, logical_bytes);
    }
}