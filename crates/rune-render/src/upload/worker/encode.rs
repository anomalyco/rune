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
    upload_batch_shared_encoder(worker, device, queue, batch);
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

struct StagedCopy {
    texture: wgpu::Texture,
    mip_level: u32,
    offset: u64,
    bytes_per_row: u32,
    rows_per_image: u32,
    extent: wgpu::Extent3d,
}

struct PendingPublish<'a> {
    payload: &'a GpuUploadPayload,
    uploaded: Arc<UploadedImageTexture>,
    logical_bytes: u64,
    budget_head: Option<(u64, Arc<dyn rune_image::GpuHeadControl>, bool)>,
}

fn align_up(v: usize, align: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}

fn append_staged_rows(
    staging: &mut Vec<u8>,
    src: &[u8],
    src_row_bytes: usize,
    rows: usize,
) -> (u64, u32) {
    let aligned_off = align_up(staging.len(), STAGING_SLICE_ALIGN);
    staging.resize(aligned_off, 0);
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    let padded_row = align_up(src_row_bytes, align);
    if padded_row == src_row_bytes {
        staging.extend_from_slice(&src[..src_row_bytes * rows]);
    } else {
        let start = staging.len();
        staging.resize(start + padded_row * rows, 0);
        for r in 0..rows {
            let dst_off = start + r * padded_row;
            let src_off = r * src_row_bytes;
            staging[dst_off..dst_off + src_row_bytes]
                .copy_from_slice(&src[src_off..src_off + src_row_bytes]);
        }
    }
    (aligned_off as u64, padded_row as u32)
}

fn flush_staged_batch(
    worker: &ImageUploadWorker,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    staging: &mut Vec<u8>,
    copies: &mut Vec<StagedCopy>,
    publishes: &mut Vec<PendingPublish<'_>>,
) {
    if copies.is_empty() {
        staging.clear();
        publishes.clear();
        return;
    }
    let device_key = worker.device_key();
    let buf_len = align_up(staging.len().max(4), 4);
    staging.resize(buf_len, 0);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rune image batch staging"),
        size: buf_len as u64,
        usage: wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: true,
    });
    {
        let Ok(mut view) = buffer.slice(..).get_mapped_range_mut() else {
            staging.clear();
            copies.clear();
            for item in publishes.drain(..) {
                if let Some((_, ctrl, _)) = item.budget_head {
                    ctrl.release();
                }
                item.payload.cancel(device_key);
            }
            return;
        };
        view.copy_from_slice(staging);
    }
    buffer.unmap();

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("rune image batch upload"),
    });
    for copy in copies.drain(..) {
        #[cfg(any(test, feature = "test-hooks"))]
        super::note_texture_write();
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: copy.offset,
                    bytes_per_row: Some(copy.bytes_per_row),
                    rows_per_image: Some(copy.rows_per_image),
                },
            },
            wgpu::TexelCopyTextureInfo {
                texture: &copy.texture,
                mip_level: copy.mip_level,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            copy.extent,
        );
    }
    queue.submit([encoder.finish()]);
    #[cfg(any(test, feature = "test-hooks"))]
    super::note_upload_encoder_submitted();

    staging.clear();
    for item in publishes.drain(..) {
        if !worker.is_live() || !item.payload.is_alive() {
            if let Some((_, ctrl, _)) = item.budget_head {
                ctrl.release();
            }
            item.payload.cancel(device_key);
            continue;
        }
        if let Some(slot) = item.payload.publish_with_budget(
            device_key,
            worker.alive_weak(),
            item.uploaded,
            item.budget_head,
        ) {
            worker.record_resident(slot, item.logical_bytes);
        }
    }
}

fn upload_batch_shared_encoder(
    worker: &ImageUploadWorker,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    batch: &[GpuUploadPayload],
) {
    let device_key = worker.device_key();
    let budgeted = rune_image::gpu_budget_active();
    let max_buf = (device.limits().max_buffer_size as usize).min(MAX_BATCH_STAGING_BYTES);
    let mut staging: Vec<u8> = Vec::new();
    let mut copies: Vec<StagedCopy> = Vec::new();
    let mut publishes: Vec<PendingPublish<'_>> = Vec::new();

    for payload in batch {
        if !worker.is_live() || !payload.is_alive() {
            payload.cancel(device_key);
            continue;
        }
        if budgeted && !payload.has_live_tail(device_key) {
            let _ = worker.ensure_tail(device, queue, payload);
        }
        let Some(plan) = prepare_staged_head(worker, device, payload, budgeted) else {
            payload.cancel(device_key);
            continue;
        };
        if plan.estimated_bytes > max_buf {
            // Single image exceeds batch staging cap: flush pending batch and upload via queue.
            flush_staged_batch(worker, device, queue, &mut staging, &mut copies, &mut publishes);
            upload_payload(worker, device, queue, payload);
            continue;
        }
        if !copies.is_empty() && staging.len().saturating_add(plan.estimated_bytes) > max_buf {
            flush_staged_batch(worker, device, queue, &mut staging, &mut copies, &mut publishes);
        }
        let mut ok = true;
        for level in plan.levels {
            if !worker.is_live() || !payload.is_alive() {
                ok = false;
                break;
            }
            let (offset, bytes_per_row) =
                append_staged_rows(&mut staging, &level.bytes, level.src_row_bytes, level.rows);
            copies.push(StagedCopy {
                texture: plan.texture.clone(),
                mip_level: level.mip_level,
                offset,
                bytes_per_row,
                rows_per_image: level.rows as u32,
                extent: level.extent,
            });
        }
        if !ok {
            if let Some((_, ctrl, _)) = plan.budget_head {
                ctrl.release();
            }
            payload.cancel(device_key);
            continue;
        }
        publishes.push(PendingPublish {
            payload,
            uploaded: plan.uploaded,
            logical_bytes: plan.logical_bytes,
            budget_head: plan.budget_head,
        });
    }
    flush_staged_batch(worker, device, queue, &mut staging, &mut copies, &mut publishes);
}

struct PreparedLevel<'a> {
    mip_level: u32,
    bytes: std::borrow::Cow<'a, [u8]>,
    src_row_bytes: usize,
    rows: usize,
    extent: wgpu::Extent3d,
}

struct PreparedHead<'a> {
    texture: wgpu::Texture,
    uploaded: Arc<UploadedImageTexture>,
    logical_bytes: u64,
    budget_head: Option<(u64, Arc<dyn rune_image::GpuHeadControl>, bool)>,
    levels: Vec<PreparedLevel<'a>>,
    estimated_bytes: usize,
}

fn prepare_staged_head<'a>(
    worker: &ImageUploadWorker,
    device: &wgpu::Device,
    payload: &'a GpuUploadPayload,
    budgeted: bool,
) -> Option<PreparedHead<'a>> {
    let device_key = worker.device_key();
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    if payload.is_blocks() {
        let info = payload.block_info()?;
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
            return None;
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
            let mut levels = Vec::with_capacity(effective_mips as usize);
            let mut estimated = 0usize;
            for lv in 0..effective_mips {
                let (virt_w, virt_h, bytes) = payload.block_level(lv as usize)?;
                let pw = virt_w.next_multiple_of(bw);
                let ph = virt_h.next_multiple_of(bh);
                let row_bytes = ((pw / bw) * 16) as usize;
                let rows = (ph / bh) as usize;
                estimated = estimated
                    .saturating_add(STAGING_SLICE_ALIGN)
                    .saturating_add(align_up(row_bytes, align).saturating_mul(rows));
                levels.push(PreparedLevel {
                    mip_level: lv,
                    bytes: std::borrow::Cow::Borrowed(bytes),
                    src_row_bytes: row_bytes,
                    rows,
                    extent: wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
                });
            }
            let texture = Renderer::block_image_texture(
                device,
                target_format,
                phys_base_w,
                phys_base_h,
                effective_mips,
            );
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
                texture: texture.clone(),
                device_key,
                generation: payload.generation,
                format: target_format,
                base_mip: 0,
                mip_count: effective_mips,
                is_block_native: true,
            });
            return Some(PreparedHead {
                texture,
                uploaded,
                logical_bytes,
                budget_head,
                levels,
                estimated_bytes: estimated,
            });
        }

        // Software RGBA fallback when device lacks ASTC/BC7.
        let mut base_mip = 0usize;
        let mut decoded_levels = Vec::new();
        for lv in 0..effective_mips as usize {
            let (w, h, rgba) = payload.decode_block_level_rgba(lv)?;
            if decoded_levels.is_empty() {
                if w == 0 || h == 0 || w.max(h) > worker.max_texture_dim() {
                    base_mip = lv + 1;
                    continue;
                }
                base_mip = lv;
            }
            decoded_levels.push((w, h, rgba));
        }
        let &(bw0, bh0, _) = decoded_levels.first()?;
        let fallback_format = if info.srgb {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        let gpu_mips = decoded_levels.len() as u32;
        let mut levels = Vec::with_capacity(decoded_levels.len());
        let mut estimated = 0usize;
        for (i, (w, h, rgba)) in decoded_levels.into_iter().enumerate() {
            let row_bytes = (w as usize) * 4;
            let rows = h as usize;
            estimated = estimated
                .saturating_add(STAGING_SLICE_ALIGN)
                .saturating_add(align_up(row_bytes, align).saturating_mul(rows));
            levels.push(PreparedLevel {
                mip_level: i as u32,
                bytes: std::borrow::Cow::Owned(rgba),
                src_row_bytes: row_bytes,
                rows,
                extent: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            });
        }
        let texture =
            Renderer::standalone_image_texture(device, fallback_format, bw0, bh0, gpu_mips);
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
            texture: texture.clone(),
            device_key,
            generation: payload.generation,
            format: fallback_format,
            base_mip: base_mip as u32,
            mip_count: gpu_mips,
            is_block_native: false,
        });
        return Some(PreparedHead {
            texture,
            uploaded,
            logical_bytes,
            budget_head,
            levels,
            estimated_bytes: estimated,
        });
    }

    let total_mips = payload.mip_count();
    if total_mips == 0 {
        payload.cancel(device_key);
        return None;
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
        return None;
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
        return None;
    }
    let gpu_mips = (effective_mips - base_mip) as u32;
    let mut levels = Vec::with_capacity(gpu_mips as usize);
    let mut estimated = 0usize;
    for lv in 0..gpu_mips {
        let (w, h, bytes) = payload.rgba_mip(base_mip + lv as usize)?;
        let row_bytes = (w as usize) * 4;
        let rows = h as usize;
        estimated = estimated
            .saturating_add(STAGING_SLICE_ALIGN)
            .saturating_add(align_up(row_bytes, align).saturating_mul(rows));
        levels.push(PreparedLevel {
            mip_level: lv,
            bytes: std::borrow::Cow::Borrowed(bytes),
            src_row_bytes: row_bytes,
            rows,
            extent: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        });
    }
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let texture =
        Renderer::standalone_image_texture(device, format, base_dims.0, base_dims.1, gpu_mips);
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
        texture: texture.clone(),
        device_key,
        generation: payload.generation,
        format,
        base_mip: base_mip as u32,
        mip_count: gpu_mips,
        is_block_native: false,
    });
    Some(PreparedHead {
        texture,
        uploaded,
        logical_bytes,
        budget_head,
        levels,
        estimated_bytes: estimated,
    })
}

pub(super) fn upload_payload(
    worker: &ImageUploadWorker,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    payload: &GpuUploadPayload,
) {
    let device_key = worker.device_key();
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