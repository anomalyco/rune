//! Off-UI-thread GPU texture creation, zero-blit Apple Silicon `replaceRegion` uploads, and
//! batched shared-`CommandEncoder` uploads for non-Shared backends (`ImageUploadWorker`).

use std::sync::Arc;

use rune_image::{GpuImageUploader, GpuUploadPayload};

use super::{ImageUploadWorker, UploadedImageTexture};
use crate::Renderer;
use crate::upload::compressed::{all_mip_block_grids_match, block_wgpu_format};

/// Maximum staging bytes packed into a single batched `CommandEncoder` submission on non-Shared
/// backends (DX12, Vulkan, wgpu Metal, Intel/paravirtual Metal).
const MAX_BATCH_STAGING_BYTES: usize = 8 * 1024 * 1024;
/// Sub-allocation offset alignment inside a shared staging buffer (multiple of 256, 16, 8, and 4).
const STAGING_SLICE_ALIGN: usize = 512;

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
    device: &wgpu::Device,
    queue: &wgpu::Queue,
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
    device: &wgpu::Device,
    queue: &wgpu::Queue,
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
    if budgeted && !payload.has_live_tail(device_key) {
        let _ = worker.ensure_tail(device, queue, payload);
    }
    if payload.is_blocks() {
        upload_block_payload(worker, device, queue, payload);
        return;
    }
    let total_mips = payload.mip_count();
    if total_mips == 0 {
        payload.cancel(device_key);
        return;
    }
    let effective_mips = if budgeted {
        rune_image::head_mip_count(payload.size(), total_mips)
    } else {
        total_mips
    };
    if effective_mips == 0 {
        if budgeted {
            payload.release_gpu_only_cpu();
        }
        payload.cancel(device_key);
        return;
    }
    let mut base_mip = 0usize;
    let mut base_dims = (0u32, 0u32);
    while base_mip < effective_mips {
        if let Some((w, h, _)) = payload.rgba_mip(base_mip)
            && w > 0
            && h > 0
            && w.max(h) <= worker.max_texture_dim()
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
    let gpu_mips = (effective_mips - base_mip) as u32;
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let texture =
        Renderer::standalone_image_texture(device, format, base_dims.0, base_dims.1, gpu_mips);
    for lv in 0..gpu_mips {
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            return;
        }
        let logical_lv = base_mip + lv as usize;
        let Some((w, h, bytes)) = payload.rgba_mip(logical_lv) else {
            payload.cancel(device_key);
            return;
        };
        #[cfg(any(test, feature = "test-hooks"))]
        let hook = if lv == 0 && h >= 2 {
            super::lookup_half_write_hook(device_key, payload.id)
        } else {
            None
        };
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = hook {
            let mid = h / 2;
            let split = (mid as usize) * (w as usize) * 4;
            write_rgba_region(queue, &texture, lv, 0, w, mid, &bytes[..split]);
            hook();
            if !worker.is_live() || !payload.is_alive() {
                payload.cancel(device_key);
                return;
            }
            write_rgba_region(queue, &texture, lv, mid, w, h - mid, &bytes[split..]);
            continue;
        }
        write_rgba_region(queue, &texture, lv, 0, w, h, bytes);
    }
    if !worker.is_live() || !payload.is_alive() {
        payload.cancel(device_key);
        return;
    }
    let logical_bytes = crate::residency::texture_logical_bytes(&texture);
    let budget_head = budgeted.then(|| {
        let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
        let control = crate::upload::head_control::ManagedHeadTexture::new(
            texture.clone(),
            Some(payload.slot_weak()),
            device_key,
            supports_purgeable,
        );
        (logical_bytes, control, supports_purgeable)
    });
    let uploaded = Arc::new(UploadedImageTexture {
        texture,
        device_key,
        generation: payload.generation,
        format,
        base_mip: base_mip as u32,
        mip_count: gpu_mips,
        is_block_native: false,
    });
    if let Some(slot) =
        payload.publish_with_budget(device_key, worker.alive_weak(), uploaded, budget_head)
    {
        worker.record_resident(slot, logical_bytes);
    }
}

fn write_rgba_region(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    mip_level: u32,
    y: u32,
    width: u32,
    height: u32,
    bytes: &[u8],
) {
    #[cfg(any(test, feature = "test-hooks"))]
    super::note_texture_write();
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level,
            origin: wgpu::Origin3d { x: 0, y, z: 0 },
            aspect: wgpu::TextureAspect::All,
        },
        bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
}

fn upload_block_payload(
    worker: &ImageUploadWorker,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    payload: &GpuUploadPayload,
) {
    let device_key = worker.device_key();
    let Some(info) = payload.block_info() else {
        payload.cancel(device_key);
        return;
    };
    let (bw, bh) = info.format.block_dimensions();
    let phys_base_w = info.base_size[0].next_multiple_of(bw);
    let phys_base_h = info.base_size[1].next_multiple_of(bh);
    let feats = device.features();
    let native_ok = match info.format {
        rune_image::BlockFormat::Bc7 => feats.contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
        rune_image::BlockFormat::Astc { .. } => {
            feats.contains(wgpu::Features::TEXTURE_COMPRESSION_ASTC)
        }
    };
    let target_format = block_wgpu_format(info.format, info.srgb);
    let budgeted = rune_image::gpu_budget_active();
    let effective_mips = if budgeted {
        rune_image::head_mip_count(info.base_size, info.mip_count as usize) as u32
    } else {
        info.mip_count
    };
    if effective_mips == 0 {
        if budgeted {
            payload.release_gpu_only_cpu();
        }
        payload.cancel(device_key);
        return;
    }
    let multi_mip_ok = native_ok
        && phys_base_w.max(phys_base_h) <= worker.max_texture_dim()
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
        let texture = Renderer::block_image_texture(
            device,
            target_format,
            phys_base_w,
            phys_base_h,
            effective_mips,
        );
        for lv in 0..effective_mips {
            if !worker.is_live() || !payload.is_alive() {
                payload.cancel(device_key);
                return;
            }
            let Some((virt_w, virt_h, bytes)) = payload.block_level(lv as usize) else {
                payload.cancel(device_key);
                return;
            };
            let pw = virt_w.next_multiple_of(bw);
            let ph = virt_h.next_multiple_of(bh);
            let row_bytes = (pw / bw) * 16;
            let rows = ph / bh;
            #[cfg(any(test, feature = "test-hooks"))]
            super::note_texture_write();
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
                wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
            );
        }
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            return;
        }
        let logical_bytes = crate::residency::texture_logical_bytes(&texture);
        let budget_head = budgeted.then(|| {
            let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
            let control = crate::upload::head_control::ManagedHeadTexture::new(
                texture.clone(),
                Some(payload.slot_weak()),
                device_key,
                supports_purgeable,
            );
            (logical_bytes, control, supports_purgeable)
        });
        let uploaded = Arc::new(UploadedImageTexture {
            texture,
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

    let mut base_mip = 0usize;
    let total_mips = effective_mips as usize;
    let mut decoded_levels = Vec::new();
    for lv in 0..total_mips {
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            return;
        }
        let Some((w, h, rgba)) = payload.decode_block_level_rgba(lv) else {
            payload.cancel(device_key);
            return;
        };
        if decoded_levels.is_empty() {
            if w == 0 || h == 0 || w.max(h) > worker.max_texture_dim() {
                base_mip = lv + 1;
                continue;
            }
            base_mip = lv;
        }
        decoded_levels.push((w, h, rgba));
    }
    let Some(&(bw0, bh0, _)) = decoded_levels.first() else {
        payload.cancel(device_key);
        return;
    };
    let fallback_format = if info.srgb {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    let gpu_mips = decoded_levels.len() as u32;
    let texture = Renderer::standalone_image_texture(device, fallback_format, bw0, bh0, gpu_mips);
    for (i, (w, h, rgba)) in decoded_levels.iter().enumerate() {
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            return;
        }
        write_rgba_region(queue, &texture, i as u32, 0, *w, *h, rgba);
    }
    let logical_bytes = crate::residency::texture_logical_bytes(&texture);
    let budget_head = budgeted.then(|| {
        let supports_purgeable = rune_gpu::supports_purgeable_textures(device);
        let control = crate::upload::head_control::ManagedHeadTexture::new(
            texture.clone(),
            Some(payload.slot_weak()),
            device_key,
            supports_purgeable,
        );
        (logical_bytes, control, supports_purgeable)
    });
    let uploaded = Arc::new(UploadedImageTexture {
        texture,
        device_key,
        generation: payload.generation,
        format: fallback_format,
        base_mip: base_mip as u32,
        mip_count: gpu_mips,
        is_block_native: false,
    });
    if let Some(slot) =
        payload.publish_with_budget(device_key, worker.alive_weak(), uploaded, budget_head)
    {
        worker.record_resident(slot, logical_bytes);
    }
}