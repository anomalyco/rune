//! Batched shared-`CommandEncoder` upload path for non-Shared GPU backends (DX12, Vulkan, wgpu
//! Metal, Intel/paravirtual Metal), with transactional mid-mip cancellation rollback (#6505).

use std::sync::Arc;

use rune_image::{GpuImageUploader, GpuUploadPayload};

use super::encode::{
    expected_mip_dims, finish_tail_only_payload, plan_block_levels, plan_rgba_levels,
    run_validated_head_before_tail, upload_payload, validate_rgba_mip_chain_header,
    validate_rgba_mip_level,
};
use super::{ImageUploadWorker, UploadedImageTexture};
use crate::Renderer;
use crate::upload::compressed::{all_mip_block_grids_match, block_wgpu_format};
use crate::upload::head_control::{
    checked_block_phys_dims, checked_rgba_write_layout, max_mip_level_count,
};
use crate::upload::tail_pool::validate_block_fallback_source;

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

enum StagedHeadPlan<'a> {
    Ready(PreparedHead<'a>),
    TailOnly,
    Oversized,
    Invalid,
}

#[derive(Debug, PartialEq, Eq)]
enum LevelCheck {
    Ok(usize),
    Oversized,
    Invalid,
}

#[inline]
fn checked_align_up(v: usize, align: usize) -> Option<usize> {
    if !align.is_power_of_two() {
        return None;
    }
    v.checked_add(align - 1).map(|x| x & !(align - 1))
}

#[inline]
fn max_batch_buffer_cap(max_buffer_size: u64) -> usize {
    usize::try_from(max_buffer_size)
        .unwrap_or(usize::MAX)
        .min(MAX_BATCH_STAGING_BYTES)
}

fn accumulate_staged_level(
    estimated: usize,
    max_buf: usize,
    align: usize,
    row_bytes: usize,
    rows: usize,
    bytes_len: usize,
) -> LevelCheck {
    if row_bytes == 0 || rows == 0 {
        return LevelCheck::Invalid;
    }
    let Some(src_total) = row_bytes.checked_mul(rows) else {
        return LevelCheck::Invalid;
    };
    if bytes_len < src_total || u32::try_from(rows).is_err() {
        return LevelCheck::Invalid;
    }
    let Some(padded_row) = checked_align_up(row_bytes, align) else {
        return LevelCheck::Invalid;
    };
    if u32::try_from(padded_row).is_err() {
        return LevelCheck::Invalid;
    }
    let Some(padded_total) = padded_row.checked_mul(rows) else {
        return LevelCheck::Oversized;
    };
    let Some(next) = estimated
        .checked_add(STAGING_SLICE_ALIGN)
        .and_then(|v| v.checked_add(padded_total))
    else {
        return LevelCheck::Oversized;
    };
    if next > max_buf {
        LevelCheck::Oversized
    } else {
        LevelCheck::Ok(next)
    }
}

#[allow(clippy::too_many_arguments)]
fn stage_planned_level<'a>(
    estimated: usize,
    max_buf: usize,
    align: usize,
    mip_level: u32,
    width: u32,
    height: u32,
    bpr: u32,
    rows: u32,
    bytes: std::borrow::Cow<'a, [u8]>,
) -> Result<(usize, PreparedLevel<'a>), LevelCheck> {
    let (Some(src_row_bytes), Some(rows_usize)) =
        (usize::try_from(bpr).ok(), usize::try_from(rows).ok())
    else {
        return Err(LevelCheck::Invalid);
    };
    let next = match accumulate_staged_level(
        estimated,
        max_buf,
        align,
        src_row_bytes,
        rows_usize,
        bytes.len(),
    ) {
        LevelCheck::Ok(next) => next,
        other => return Err(other),
    };
    Ok((
        next,
        PreparedLevel {
            mip_level,
            bytes,
            src_row_bytes,
            rows: rows_usize,
            extent: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn precheck_block_fallback_level(
    base_dims: Option<(u32, u32)>,
    rel_lv: u32,
    remaining: u32,
    w: u32,
    h: u32,
    max_dim: u32,
    estimated: usize,
    max_buf: usize,
    align: usize,
) -> LevelCheck {
    let valid_dims = match base_dims {
        None => validate_rgba_mip_chain_header(w, h, remaining, max_dim),
        Some((bw0, bh0)) => (w, h) == expected_mip_dims(bw0, bh0, rel_lv),
    };
    if !valid_dims {
        return LevelCheck::Invalid;
    }
    let Some(bpr) = checked_rgba_write_layout(w, h, max_dim, usize::MAX) else {
        return LevelCheck::Invalid;
    };
    let (Some(row_bytes), Some(rows)) = (usize::try_from(bpr).ok(), usize::try_from(h).ok()) else {
        return LevelCheck::Invalid;
    };
    let Some(min_bytes) = row_bytes.checked_mul(rows) else {
        return LevelCheck::Invalid;
    };
    accumulate_staged_level(estimated, max_buf, align, row_bytes, rows, min_bytes)
}

#[allow(clippy::too_many_arguments)]
fn finalize_prepared_head<'a>(
    device: &rune_gpu::Device,
    device_key: u64,
    payload: &GpuUploadPayload,
    budgeted: bool,
    texture: rune_gpu::Texture,
    format: rune_gpu::TextureFormat,
    base_mip: u32,
    mip_count: u32,
    is_block_native: bool,
    levels: Vec<PreparedLevel<'a>>,
    estimated_bytes: usize,
) -> StagedHeadPlan<'a> {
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
        per_mip: Vec::new(),
        device_key,
        generation: payload.generation,
        format,
        base_mip,
        mip_count,
        is_block_native,
    });
    StagedHeadPlan::Ready(PreparedHead {
        texture,
        uploaded,
        logical_bytes,
        budget_head,
        levels,
        estimated_bytes,
    })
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
) -> Option<(u64, u32, u32)> {
    if src_row_bytes == 0 || rows == 0 {
        return None;
    }
    let rows_u32 = u32::try_from(rows).ok()?;
    let src_total = src_row_bytes.checked_mul(rows)?;
    if src.len() < src_total {
        return None;
    }
    let align = rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    let padded_row = checked_align_up(src_row_bytes, align)?;
    let padded_row_u32 = u32::try_from(padded_row).ok()?;
    let padded_total = padded_row.checked_mul(rows)?;
    let aligned_off = checked_align_up(staging.len(), STAGING_SLICE_ALIGN)?;
    let end = aligned_off.checked_add(padded_total)?;
    if end > isize::MAX as usize {
        return None;
    }
    let aligned_off_u64 = u64::try_from(aligned_off).ok()?;

    staging.resize(aligned_off, 0);
    if padded_row == src_row_bytes {
        staging.extend_from_slice(&src[..src_total]);
    } else {
        staging.resize(end, 0);
        for r in 0..rows {
            let dst_off = aligned_off + r * padded_row;
            let src_off = r * src_row_bytes;
            staging[dst_off..dst_off + src_row_bytes]
                .copy_from_slice(&src[src_off..src_off + src_row_bytes]);
        }
    }
    Some((aligned_off_u64, padded_row_u32, rows_u32))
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
    let Some(buf_len) = checked_align_up(staging.len().max(4), 4) else {
        staging.clear();
        copies.clear();
        cancel_pending_publishes(device_key, publishes);
        return;
    };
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
    let max_buf = max_batch_buffer_cap(device.limits().max_buffer_size);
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
        let plan = match prepare_staged_head(worker, device, payload, budgeted, max_buf) {
            StagedHeadPlan::Ready(plan) => plan,
            StagedHeadPlan::TailOnly => {
                finish_tail_only_payload(worker, device, queue, device_key, payload, budgeted);
                continue;
            }
            StagedHeadPlan::Oversized => {
                flush_staged_batch(worker, device, queue, &mut staging, &mut copies, &mut publishes);
                upload_payload(worker, device, queue, payload);
                continue;
            }
            StagedHeadPlan::Invalid => {
                payload.cancel(device_key);
                continue;
            }
        };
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
            let Some((offset, bytes_per_row, rows_per_image)) =
                append_staged_rows(&mut staging, &level.bytes, level.src_row_bytes, level.rows)
            else {
                ok = false;
                break;
            };
            copies.push(StagedCopy {
                texture: plan.texture.clone(),
                mip_level: level.mip_level,
                offset,
                bytes_per_row,
                rows_per_image,
                extent: level.extent,
            });
        }
        if run_validated_head_before_tail(
            budgeted && !payload.has_live_tail(device_key),
            || ok.then_some(()),
            || {
                let _ = worker.ensure_tail(device, queue, payload);
            },
        )
        .is_none()
        {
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
    max_buf: usize,
) -> StagedHeadPlan<'a> {
    let device_key = worker.device_key();
    let max_dim = worker.max_texture_dim();
    let align = rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    if payload.is_blocks() {
        let Some(info) = payload.block_info() else {
            return StagedHeadPlan::Invalid;
        };
        if !info.format.is_valid() {
            return StagedHeadPlan::Invalid;
        }
        let Some((phys_base_w, phys_base_h)) =
            checked_block_phys_dims(info.format, info.base_size[0], info.base_size[1], u32::MAX)
        else {
            return StagedHeadPlan::Invalid;
        };
        if info.mip_count == 0 || info.mip_count > max_mip_level_count(phys_base_w, phys_base_h) {
            return StagedHeadPlan::Invalid;
        }
        let (bw, bh) = info.format.block_dimensions();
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
            return StagedHeadPlan::TailOnly;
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
            let Some(planned) = plan_block_levels(
                info.format,
                phys_base_w,
                phys_base_h,
                effective_mips,
                max_dim,
                |lv| payload.block_level(lv as usize),
            ) else {
                return StagedHeadPlan::Invalid;
            };
            let mut levels = Vec::with_capacity(planned.len());
            let mut estimated = 0usize;
            for (lv, pw, ph, row_bytes, rows, bytes) in planned {
                match stage_planned_level(
                    estimated,
                    max_buf,
                    align,
                    lv,
                    pw,
                    ph,
                    row_bytes,
                    rows,
                    std::borrow::Cow::Borrowed(bytes),
                ) {
                    Ok((next, level)) => {
                        estimated = next;
                        levels.push(level);
                    }
                    Err(LevelCheck::Oversized) => return StagedHeadPlan::Oversized,
                    Err(LevelCheck::Invalid | LevelCheck::Ok(_)) => return StagedHeadPlan::Invalid,
                }
            }
            let texture = Renderer::block_image_texture(
                device,
                target_format,
                phys_base_w,
                phys_base_h,
                effective_mips,
            );
            return finalize_prepared_head(
                device,
                device_key,
                payload,
                budgeted,
                texture,
                target_format,
                0,
                effective_mips,
                true,
                levels,
                estimated,
            );
        }

        if native_ok { return StagedHeadPlan::Oversized; }

        let mut base_mip = 0usize;
        let mut base_dims = None;
        let total_mips = effective_mips as usize;
        let mut levels = Vec::new();
        let mut estimated = 0usize;
        for lv in 0..total_mips {
            let rel_lv = levels.len() as u32;
            let remaining = (total_mips - lv) as u32;
            let Some((src_w, src_h, src_bytes)) = payload.block_level(lv) else {
                return StagedHeadPlan::Invalid;
            };
            if base_dims.is_none() && (src_w == 0 || src_h == 0 || src_w.max(src_h) > max_dim) {
                base_mip = lv + 1;
                continue;
            }
            if !validate_block_fallback_source(info.format, src_w, src_h, max_dim, src_bytes.len())
            {
                return StagedHeadPlan::Invalid;
            }
            match precheck_block_fallback_level(
                base_dims, rel_lv, remaining, src_w, src_h, max_dim, estimated, max_buf, align,
            ) {
                LevelCheck::Ok(_) => {}
                LevelCheck::Oversized => return StagedHeadPlan::Oversized,
                LevelCheck::Invalid => return StagedHeadPlan::Invalid,
            }
            let Some((w, h, rgba)) = payload.decode_block_level_rgba(lv) else {
                return StagedHeadPlan::Invalid;
            };
            if (w, h) != (src_w, src_h) {
                return StagedHeadPlan::Invalid;
            }
            let (bw0, bh0) = match base_dims {
                None => {
                    if !validate_rgba_mip_chain_header(w, h, remaining, max_dim) {
                        return StagedHeadPlan::Invalid;
                    }
                    base_mip = lv;
                    base_dims = Some((w, h));
                    (w, h)
                }
                Some(dims) => dims,
            };
            let Some(bpr) = validate_rgba_mip_level(bw0, bh0, rel_lv, w, h, max_dim, rgba.len())
            else {
                return StagedHeadPlan::Invalid;
            };
            match stage_planned_level(
                estimated,
                max_buf,
                align,
                rel_lv,
                w,
                h,
                bpr,
                h,
                std::borrow::Cow::Owned(rgba),
            ) {
                Ok((next, level)) => {
                    estimated = next;
                    levels.push(level);
                }
                Err(LevelCheck::Oversized) => return StagedHeadPlan::Oversized,
                Err(LevelCheck::Invalid | LevelCheck::Ok(_)) => return StagedHeadPlan::Invalid,
            }
        }
        let Some((bw0, bh0)) = base_dims else {
            return StagedHeadPlan::Invalid;
        };
        let (Some(gpu_mips), Some(base_mip_u32)) =
            (u32::try_from(levels.len()).ok(), u32::try_from(base_mip).ok())
        else {
            return StagedHeadPlan::Invalid;
        };
        if !validate_rgba_mip_chain_header(bw0, bh0, gpu_mips, max_dim) {
            return StagedHeadPlan::Invalid;
        }
        let fallback_format = if info.srgb {
            rune_gpu::TextureFormat::Rgba8UnormSrgb
        } else {
            rune_gpu::TextureFormat::Rgba8Unorm
        };
        let texture =
            Renderer::standalone_image_texture(device, fallback_format, bw0, bh0, gpu_mips);
        return finalize_prepared_head(
            device,
            device_key,
            payload,
            budgeted,
            texture,
            fallback_format,
            base_mip_u32,
            gpu_mips,
            false,
            levels,
            estimated,
        );
    }

    let total_mips = payload.mip_count();
    let base_size = payload.size();
    if total_mips == 0
        || base_size[0] == 0
        || base_size[1] == 0
        || total_mips > max_mip_level_count(base_size[0], base_size[1]) as usize
    {
        return StagedHeadPlan::Invalid;
    }
    let effective_mips = if budgeted {
        rune_image::head_mip_count(base_size, total_mips)
    } else {
        total_mips
    };
    if effective_mips == 0 {
        return StagedHeadPlan::TailOnly;
    }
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
        return StagedHeadPlan::Invalid;
    }
    let (Some(gpu_mips), Some(base_mip_u32)) = (
        u32::try_from(effective_mips - base_mip).ok(),
        u32::try_from(base_mip).ok(),
    ) else {
        return StagedHeadPlan::Invalid;
    };
    let Some(planned) = plan_rgba_levels(base_dims.0, base_dims.1, gpu_mips, max_dim, |lv| {
        payload.rgba_mip(base_mip + lv as usize)
    }) else {
        return StagedHeadPlan::Invalid;
    };
    let mut levels = Vec::with_capacity(planned.len());
    let mut estimated = 0usize;
    for (lv, w, h, bpr, bytes) in planned {
        match stage_planned_level(
            estimated,
            max_buf,
            align,
            lv,
            w,
            h,
            bpr,
            h,
            std::borrow::Cow::Borrowed(bytes),
        ) {
            Ok((next, level)) => {
                estimated = next;
                levels.push(level);
            }
            Err(LevelCheck::Oversized) => return StagedHeadPlan::Oversized,
            Err(LevelCheck::Invalid | LevelCheck::Ok(_)) => return StagedHeadPlan::Invalid,
        }
    }
    let format = rune_gpu::TextureFormat::Rgba8UnormSrgb;
    let texture =
        Renderer::standalone_image_texture(device, format, base_dims.0, base_dims.1, gpu_mips);
    finalize_prepared_head(
        device,
        device_key,
        payload,
        budgeted,
        texture,
        format,
        base_mip_u32,
        gpu_mips,
        false,
        levels,
        estimated,
    )
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use rune_image::BlockFormat;

    use crate::upload::tail_pool::validate_block_fallback_source;

    use super::super::encode::{
        plan_block_levels, plan_rgba_levels, run_validated_head_before_tail,
    };
    use super::{
        LevelCheck, MAX_BATCH_STAGING_BYTES, STAGING_SLICE_ALIGN, accumulate_staged_level,
        append_staged_rows, checked_align_up, max_batch_buffer_cap, precheck_block_fallback_level,
        rollback_staged_payload, stage_planned_level,
    };

    /// Regression test (#6505): cancelling a payload between mip levels rolls back both its
    /// staged bytes and queued copy descriptors while preserving earlier payloads in the batch.
    #[test]
    fn mid_mip_cancellation_rolls_back_staged_copies_and_bytes() {
        let mut staging = Vec::new();
        let mut copies: Vec<(&'static str, u32, u64)> = Vec::new();

        // Payload A stages 2 mip levels successfully.
        let (off_a0, _, rows_a0) =
            append_staged_rows(&mut staging, &[1u8; 64], 16, 4).expect("stage a0");
        assert_eq!(rows_a0, 4);
        copies.push(("tex_a", 0, off_a0));
        let (off_a1, _, rows_a1) =
            append_staged_rows(&mut staging, &[2u8; 16], 8, 2).expect("stage a1");
        assert_eq!(rows_a1, 2);
        copies.push(("tex_a", 1, off_a1));
        let staging_cp = staging.len();
        let copies_cp = copies.len();

        // Payload B stages mip 0, then cancels before mip 1 -> must roll back completely!
        let (off_b0, _, _) =
            append_staged_rows(&mut staging, &[9u8; 64], 16, 4).expect("stage b0");
        copies.push(("tex_b_destroyed", 0, off_b0));
        rollback_staged_payload(&mut staging, &mut copies, staging_cp, copies_cp);

        assert_eq!(staging.len(), staging_cp);
        assert_eq!(copies.len(), 2);
        assert!(copies.iter().all(|&(name, _, _)| name == "tex_a"));
    }

    #[test]
    fn checked_align_up_and_max_batch_buffer_cap_reject_overflow_and_32bit_4gib_truncation() {
        assert_eq!(checked_align_up(0, 0), None);
        assert_eq!(checked_align_up(16, 3), None);
        assert_eq!(checked_align_up(16, 255), None);
        assert_eq!(checked_align_up(5, 1), Some(5));
        assert_eq!(checked_align_up(0, 256), Some(0));
        assert_eq!(checked_align_up(1, 256), Some(256));
        assert_eq!(checked_align_up(256, 256), Some(256));
        assert_eq!(checked_align_up(257, 256), Some(512));
        assert_eq!(checked_align_up(usize::MAX, 2), None);
        assert_eq!(checked_align_up(usize::MAX, 256), None);
        assert_eq!(checked_align_up(usize::MAX - 10, 16), None);

        assert_eq!(max_batch_buffer_cap(0), 0);
        assert_eq!(max_batch_buffer_cap(4096), 4096);
        assert_eq!(max_batch_buffer_cap(MAX_BATCH_STAGING_BYTES as u64), MAX_BATCH_STAGING_BYTES);
        assert_eq!(
            max_batch_buffer_cap(MAX_BATCH_STAGING_BYTES as u64 + 1),
            MAX_BATCH_STAGING_BYTES,
        );
        // 4 GiB must clamp to MAX_BATCH_STAGING_BYTES rather than truncating to 0 on 32-bit.
        assert_eq!(max_batch_buffer_cap(1u64 << 32), MAX_BATCH_STAGING_BYTES);
        assert_eq!(max_batch_buffer_cap(u64::MAX), MAX_BATCH_STAGING_BYTES);

        // `append_staged_rows` rejects zero dims, short slices, and overflow without mutating.
        let mut staging = vec![0xAAu8; 7];
        assert_eq!(append_staged_rows(&mut staging, &[0u8; 64], 0, 4), None);
        assert_eq!(append_staged_rows(&mut staging, &[0u8; 64], 16, 0), None);
        assert_eq!(append_staged_rows(&mut staging, &[0u8; 63], 16, 4), None);
        assert_eq!(append_staged_rows(&mut staging, &[], usize::MAX / 2 + 1, 2), None);
        assert_eq!(append_staged_rows(&mut staging, &[], usize::MAX, 1), None);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(append_staged_rows(&mut staging, &[], 1, u32::MAX as usize + 1), None);
        assert_eq!(staging, vec![0xAAu8; 7]);

        // `accumulate_staged_level` flags invalid inputs and oversized single/multi-mip totals.
        let align = rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
        assert_eq!(accumulate_staged_level(0, MAX_BATCH_STAGING_BYTES, align, 0, 4, 64), LevelCheck::Invalid);
        assert_eq!(accumulate_staged_level(0, MAX_BATCH_STAGING_BYTES, align, 16, 0, 64), LevelCheck::Invalid);
        assert_eq!(accumulate_staged_level(0, MAX_BATCH_STAGING_BYTES, align, 16, 4, 63), LevelCheck::Invalid);
        assert_eq!(
            accumulate_staged_level(0, MAX_BATCH_STAGING_BYTES, align, 2048 * 4, 2048, 2048 * 2048 * 4),
            LevelCheck::Oversized,
        );
        let mip0 = accumulate_staged_level(
            0,
            MAX_BATCH_STAGING_BYTES,
            align,
            1400 * 4,
            1400,
            1400 * 1400 * 4,
        );
        let LevelCheck::Ok(est0) = mip0 else {
            panic!("expected mip 0 to fit within 8 MiB batch cap, got {mip0:?}");
        };
        assert_eq!(est0, STAGING_SLICE_ALIGN + 5632 * 1400);
        assert_eq!(
            accumulate_staged_level(est0, MAX_BATCH_STAGING_BYTES, align, 700 * 4, 700, 700 * 700 * 4),
            LevelCheck::Oversized,
        );
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            accumulate_staged_level(
                0,
                usize::MAX,
                align,
                u32::MAX as usize - 10,
                1,
                u32::MAX as usize - 10,
            ),
            LevelCheck::Invalid,
        );
    }

    #[test]
    fn stage_planned_level_and_precheck_block_fallback_guard_layouts() {
        let align = rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
        let rgba64 = [0u8; 64];
        let ok = stage_planned_level(
            0,
            MAX_BATCH_STAGING_BYTES,
            align,
            0,
            4,
            4,
            16,
            4,
            Cow::Borrowed(&rgba64[..]),
        );
        let Ok((next, level)) = ok else {
            panic!("expected valid 4x4 RGBA level to stage");
        };
        assert_eq!(next, STAGING_SLICE_ALIGN + align * 4);
        assert_eq!((level.mip_level, level.src_row_bytes, level.rows), (0, 16, 4));

        assert!(matches!(
            stage_planned_level(
                0,
                MAX_BATCH_STAGING_BYTES,
                align,
                0,
                4,
                4,
                16,
                4,
                Cow::Borrowed(&rgba64[..63]),
            ),
            Err(LevelCheck::Invalid),
        ));
        assert!(matches!(
            stage_planned_level(
                0,
                MAX_BATCH_STAGING_BYTES,
                align,
                0,
                4,
                4,
                0,
                4,
                Cow::Borrowed(&rgba64[..]),
            ),
            Err(LevelCheck::Invalid),
        ));
        assert!(matches!(
            stage_planned_level(
                0,
                STAGING_SLICE_ALIGN + align,
                align,
                0,
                4,
                4,
                16,
                4,
                Cow::Borrowed(&rgba64[..]),
            ),
            Err(LevelCheck::Oversized),
        ));

        // Block-to-RGBA fallback precheck enforces mip-chain count, exact dims, u32 bpr, and cap.
        assert!(matches!(
            precheck_block_fallback_level(None, 0, 5, 16, 16, 4096, 0, MAX_BATCH_STAGING_BYTES, align),
            LevelCheck::Ok(_),
        ));
        assert_eq!(
            precheck_block_fallback_level(None, 0, 6, 16, 16, 4096, 0, MAX_BATCH_STAGING_BYTES, align),
            LevelCheck::Invalid,
        );
        assert_eq!(
            precheck_block_fallback_level(None, 0, 1, 0, 16, 4096, 0, MAX_BATCH_STAGING_BYTES, align),
            LevelCheck::Invalid,
        );
        assert_eq!(
            precheck_block_fallback_level(None, 0, 1, 16, 16, 8, 0, MAX_BATCH_STAGING_BYTES, align),
            LevelCheck::Invalid,
        );
        assert_eq!(
            precheck_block_fallback_level(None, 0, 1, u32::MAX, 1, u32::MAX, 0, MAX_BATCH_STAGING_BYTES, align),
            LevelCheck::Invalid,
        );
        assert!(matches!(
            precheck_block_fallback_level(Some((16, 16)), 1, 4, 8, 8, 4096, 0, MAX_BATCH_STAGING_BYTES, align),
            LevelCheck::Ok(_),
        ));
        assert_eq!(
            precheck_block_fallback_level(Some((16, 16)), 1, 4, 4, 8, 4096, 0, MAX_BATCH_STAGING_BYTES, align),
            LevelCheck::Invalid,
        );
        assert_eq!(
            precheck_block_fallback_level(None, 0, 1, 2048, 2048, 4096, 0, MAX_BATCH_STAGING_BYTES, align),
            LevelCheck::Oversized,
        );

        // Shared planners reject invalid block formats, excessive mips, and short sub-mips up front.
        let blk16 = [0u8; 16];
        let rgba32 = [0u8; 32];
        assert!(plan_block_levels(BlockFormat::Astc { w: 0, h: 0 }, 4, 4, 1, 4096, |_| {
            Some((4, 4, &blk16[..]))
        })
        .is_none());
        assert!(plan_block_levels(BlockFormat::Bc7, 8, 8, 2, 4096, |lv| match lv {
            0 => Some((8, 8, &rgba64[..])),
            1 => Some((4, 4, &blk16[..15])),
            _ => None,
        })
        .is_none());
        assert!(plan_rgba_levels(4, 4, 2, 4096, |lv| match lv {
            0 => Some((4, 4, &rgba64[..])),
            1 => Some((4, 2, &rgba32[..])),
            _ => None,
        })
        .is_none());

        // Fallback rejects truncated compressed bytes before decode, and invalid heads skip tail allocation.
        assert!(!validate_block_fallback_source(BlockFormat::Bc7, 8, 8, 4096, 63));
        assert!(validate_block_fallback_source(BlockFormat::Bc7, 8, 8, 4096, 64));
        let events = std::cell::RefCell::new(Vec::new());
        assert!(run_validated_head_before_tail(
            true,
            || {
                events.borrow_mut().push("stage");
                stage_planned_level(
                    0,
                    MAX_BATCH_STAGING_BYTES,
                    align,
                    0,
                    4,
                    4,
                    16,
                    4,
                    Cow::Borrowed(&rgba64[..63]),
                )
                .ok()
            },
            || events.borrow_mut().push("tail"),
        )
        .is_none());
        assert_eq!(*events.borrow(), vec!["stage"]);
        events.borrow_mut().clear();
        assert!(run_validated_head_before_tail(
            true,
            || {
                events.borrow_mut().push("stage");
                stage_planned_level(
                    0,
                    MAX_BATCH_STAGING_BYTES,
                    align,
                    0,
                    4,
                    4,
                    16,
                    4,
                    Cow::Borrowed(&rgba64[..]),
                )
                .ok()
            },
            || events.borrow_mut().push("tail"),
        )
        .is_some());
        assert_eq!(*events.borrow(), vec!["stage", "tail"]);
    }
}