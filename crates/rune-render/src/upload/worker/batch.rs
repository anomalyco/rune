//! Batched shared-`CommandEncoder` upload path for non-Shared GPU backends (DX12, Vulkan, wgpu
//! Metal, Intel/paravirtual Metal), with transactional mid-mip cancellation rollback (#6505).

use std::sync::Arc;

use rune_image::{GpuImageUploader, GpuUploadPayload};

use super::encode::upload_payload;
use super::{ImageUploadWorker, UploadedImageTexture};
use crate::Renderer;
use crate::upload::compressed::{all_mip_block_grids_match, block_wgpu_format};

/// Maximum staging bytes packed into a single batched `CommandEncoder` submission on non-Shared
/// backends.
const MAX_BATCH_STAGING_BYTES: usize = 8 * 1024 * 1024;
/// Sub-allocation offset alignment inside a shared staging buffer (multiple of 256, 16, 8, and 4).
const STAGING_SLICE_ALIGN: usize = 512;

struct StagedCopy {
    texture: rune_gpu::Texture,
    mip_level: u32,
    offset: u64,
    bytes_per_row: u32,
    rows_per_image: u32,
    extent: rune_gpu::Extent3d,
}

struct PendingPublish<'a> {
    payload: &'a GpuUploadPayload,
    uploaded: Arc<UploadedImageTexture>,
    logical_bytes: u64,
    budget_head: Option<(u64, Arc<dyn rune_image::GpuHeadControl>, bool)>,
}

struct PreparedLevel<'a> {
    mip_level: u32,
    bytes: std::borrow::Cow<'a, [u8]>,
    src_row_bytes: usize,
    rows: usize,
    extent: rune_gpu::Extent3d,
}

struct PreparedHead<'a> {
    texture: rune_gpu::Texture,
    uploaded: Arc<UploadedImageTexture>,
    logical_bytes: u64,
    budget_head: Option<(u64, Arc<dyn rune_image::GpuHeadControl>, bool)>,
    levels: Vec<PreparedLevel<'a>>,
    estimated_bytes: usize,
}

#[inline]
fn align_up(v: usize, align: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}

/// Rolls back staged bytes and queued copies for a payload cancelled mid-mip so no copy in the
/// batch can ever target a destroyed texture.
fn rollback_staged_payload<T>(
    staging: &mut Vec<u8>,
    copies: &mut Vec<T>,
    staging_checkpoint: usize,
    copies_checkpoint: usize,
) {
    staging.truncate(staging_checkpoint);
    copies.truncate(copies_checkpoint);
}

fn append_staged_rows(
    staging: &mut Vec<u8>,
    src: &[u8],
    src_row_bytes: usize,
    rows: usize,
) -> (u64, u32) {
    let aligned_off = align_up(staging.len(), STAGING_SLICE_ALIGN);
    staging.resize(aligned_off, 0);
    let align = rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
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

fn cancel_pending_publishes(device_key: u64, publishes: &mut Vec<PendingPublish<'_>>) {
    for item in publishes.drain(..) {
        if let Some((_, ctrl, _)) = item.budget_head {
            ctrl.release();
        }
        item.payload.cancel(device_key);
    }
}

fn flush_staged_batch(
    worker: &ImageUploadWorker,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    staging: &mut Vec<u8>,
    copies: &mut Vec<StagedCopy>,
    publishes: &mut Vec<PendingPublish<'_>>,
) {
    let device_key = worker.device_key();
    if copies.is_empty() || !worker.is_live() {
        staging.clear();
        copies.clear();
        cancel_pending_publishes(device_key, publishes);
        return;
    }
    let buf_len = align_up(staging.len().max(4), 4);
    staging.resize(buf_len, 0);
    let buffer = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("rune image batch staging"),
        size: buf_len as u64,
        usage: rune_gpu::BufferUsages::COPY_SRC,
        mapped_at_creation: true,
    });
    {
        let Ok(mut view) = buffer.slice(..).get_mapped_range_mut() else {
            staging.clear();
            copies.clear();
            cancel_pending_publishes(device_key, publishes);
            return;
        };
        view.copy_from_slice(staging);
    }
    buffer.unmap();

    let mut encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
        label: Some("rune image batch upload"),
    });
    for copy in copies.drain(..) {
        #[cfg(any(test, feature = "test-hooks"))]
        super::note_texture_write();
        encoder.copy_buffer_to_texture(
            rune_gpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: rune_gpu::TexelCopyBufferLayout {
                    offset: copy.offset,
                    bytes_per_row: Some(copy.bytes_per_row),
                    rows_per_image: Some(copy.rows_per_image),
                },
            },
            rune_gpu::TexelCopyTextureInfo {
                texture: &copy.texture,
                mip_level: copy.mip_level,
                origin: rune_gpu::Origin3d::ZERO,
                aspect: rune_gpu::TextureAspect::All,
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

pub(super) fn upload_batch_shared_encoder(
    worker: &ImageUploadWorker,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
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
        if let Some(level) = payload.target_tail_level {
            if worker.ensure_tail_level(device, queue, payload, level) {
                payload.notify_tail_published();
            } else {
                payload.cancel(device_key);
            }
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
            flush_staged_batch(worker, device, queue, &mut staging, &mut copies, &mut publishes);
            upload_payload(worker, device, queue, payload);
            continue;
        }
        if !copies.is_empty() && staging.len().saturating_add(plan.estimated_bytes) > max_buf {
            flush_staged_batch(worker, device, queue, &mut staging, &mut copies, &mut publishes);
        }
        let staging_checkpoint = staging.len();
        let copies_checkpoint = copies.len();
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
            // Roll back any already-staged mip copies BEFORE destroying `plan.texture`.
            rollback_staged_payload(&mut staging, &mut copies, staging_checkpoint, copies_checkpoint);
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

fn prepare_staged_head<'a>(
    worker: &ImageUploadWorker,
    device: &rune_gpu::Device,
    payload: &'a GpuUploadPayload,
    budgeted: bool,
) -> Option<PreparedHead<'a>> {
    let device_key = worker.device_key();
    let align = rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    if payload.is_blocks() {
        let info = payload.block_info()?;
        let (bw, bh) = info.format.block_dimensions();
        let phys_base_w = info.base_size[0].next_multiple_of(bw);
        let phys_base_h = info.base_size[1].next_multiple_of(bh);
        let feats = device.features();
        let native_ok = match info.format {
            rune_image::BlockFormat::Bc7 => feats.contains(rune_gpu::Features::TEXTURE_COMPRESSION_BC),
            rune_image::BlockFormat::Astc { .. } => {
                feats.contains(rune_gpu::Features::TEXTURE_COMPRESSION_ASTC)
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
                    extent: rune_gpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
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
                let control = crate::upload::head_control::ManagedHeadTexture::new_control(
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
            rune_gpu::TextureFormat::Rgba8UnormSrgb
        } else {
            rune_gpu::TextureFormat::Rgba8Unorm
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
                extent: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            });
        }
        let texture =
            Renderer::standalone_image_texture(device, fallback_format, bw0, bh0, gpu_mips);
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
            extent: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        });
    }
    let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    let texture =
        Renderer::standalone_image_texture(device, format, base_dims.0, base_dims.1, gpu_mips);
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

#[cfg(test)]
mod tests {
    use super::{append_staged_rows, rollback_staged_payload};

    /// Regression test (#6505): cancelling a payload between mip levels rolls back both its
    /// staged bytes and queued copy descriptors while preserving earlier payloads in the batch.
    #[test]
    fn mid_mip_cancellation_rolls_back_staged_copies_and_bytes() {
        let mut staging = Vec::new();
        let mut copies: Vec<(&'static str, u32, u64)> = Vec::new();

        // Payload A stages 2 mip levels successfully.
        let (off_a0, _) = append_staged_rows(&mut staging, &[1u8; 64], 16, 4);
        copies.push(("tex_a", 0, off_a0));
        let (off_a1, _) = append_staged_rows(&mut staging, &[2u8; 16], 8, 2);
        copies.push(("tex_a", 1, off_a1));
        let staging_cp = staging.len();
        let copies_cp = copies.len();

        // Payload B stages mip 0, then cancels before mip 1 -> must roll back completely!
        let (off_b0, _) = append_staged_rows(&mut staging, &[9u8; 64], 16, 4);
        copies.push(("tex_b_destroyed", 0, off_b0));
        rollback_staged_payload(&mut staging, &mut copies, staging_cp, copies_cp);

        assert_eq!(staging.len(), staging_cp);
        assert_eq!(copies.len(), 2);
        assert!(copies.iter().all(|&(name, _, _)| name == "tex_a"));
    }
}