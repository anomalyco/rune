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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StagedLayout { offset: u64, bytes_per_row: u32, rows_per_image: u32 }

struct StagedCopy<'a> {
    texture: rune_gpu::Texture,
    mip_level: u32,
    bytes: std::borrow::Cow<'a, [u8]>,
    src_row_bytes: usize,
    layout: StagedLayout,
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

/// Rolls back reserved staging bytes and queued copies for a payload cancelled mid-mip so no copy
/// in the batch can ever target a destroyed texture.
fn rollback_staged_payload<T>(
    staged_len: &mut usize,
    copies: &mut Vec<T>,
    staging_checkpoint: usize,
    copies_checkpoint: usize,
) {
    *staged_len = staging_checkpoint;
    copies.truncate(copies_checkpoint);
}

fn reserve_staged_rows(cursor: &mut usize, src_len: usize, src_row_bytes: usize, rows: usize) -> Option<StagedLayout> {
    if src_row_bytes == 0 || rows == 0 { return None; }
    let rows_per_image = u32::try_from(rows).ok()?;
    if src_len < src_row_bytes.checked_mul(rows)? { return None; }
    let padded_row = checked_align_up(src_row_bytes, rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize)?;
    let bytes_per_row = u32::try_from(padded_row).ok()?;
    let padded_total = padded_row.checked_mul(rows)?;
    let aligned_off = checked_align_up(*cursor, STAGING_SLICE_ALIGN)?;
    let end = aligned_off.checked_add(padded_total)?;
    if end > isize::MAX as usize { return None; }
    let offset = u64::try_from(aligned_off).ok()?;
    *cursor = end;
    Some(StagedLayout { offset, bytes_per_row, rows_per_image })
}

/// Copies `src` rows directly into a mapped staging buffer slice at `layout.offset`, zero-filling
/// preceding alignment gaps and row padding sequentially (write-only for write-combined memory).
fn write_staged_rows(dst: &mut [u8], cursor: &mut usize, layout: StagedLayout, src: &[u8], src_row_bytes: usize) -> bool {
    let Ok(aligned_off) = usize::try_from(layout.offset) else { return false; };
    let (padded_row, rows) = (layout.bytes_per_row as usize, layout.rows_per_image as usize);
    let (Some(src_total), Some(padded_total)) = (src_row_bytes.checked_mul(rows), padded_row.checked_mul(rows)) else { return false; };
    let Some(end) = aligned_off.checked_add(padded_total) else { return false; };
    if src_row_bytes == 0 || rows == 0 || aligned_off < *cursor || padded_row < src_row_bytes || src.len() < src_total || end > dst.len() { return false; }
    if aligned_off > *cursor { dst[*cursor..aligned_off].fill(0); }
    if padded_row == src_row_bytes {
        dst[aligned_off..end].copy_from_slice(&src[..src_total]);
    } else {
        for r in 0..rows {
            let (dst_off, src_off) = (aligned_off + r * padded_row, r * src_row_bytes);
            dst[dst_off..dst_off + src_row_bytes]
                .copy_from_slice(&src[src_off..src_off + src_row_bytes]);
            dst[dst_off + src_row_bytes..dst_off + padded_row].fill(0);
        }
    }
    *cursor = end;
    true
}

fn write_staged_batch(dst: &mut [u8], copies: &mut [StagedCopy<'_>], buf_len: usize) -> bool {
    let Some(dst) = dst.get_mut(..buf_len) else { return false; };
    let mut cursor = 0usize;
    for copy in copies {
        let bytes = std::mem::take(&mut copy.bytes);
        if !write_staged_rows(dst, &mut cursor, copy.layout, &bytes, copy.src_row_bytes) { return false; }
    }
    if cursor < buf_len { dst[cursor..buf_len].fill(0); }
    true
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
    staged_len: &mut usize,
    copies: &mut Vec<StagedCopy<'_>>,
    publishes: &mut Vec<PendingPublish<'_>>,
) {
    let device_key = worker.device_key();
    let total = std::mem::take(staged_len);
    let buf_len = if copies.is_empty() || !worker.is_live() { None } else { checked_align_up(total.max(4), 4) };
    let Some(buf_len) = buf_len else {
        copies.clear();
        cancel_pending_publishes(device_key, publishes);
        return;
    };
    let buffer = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("rune image batch staging"),
        size: buf_len as u64,
        usage: rune_gpu::BufferUsages::COPY_SRC,
        mapped_at_creation: true,
    });
    let staged_ok = buffer
        .slice(..)
        .get_mapped_range_mut()
        .is_ok_and(|mut view| write_staged_batch(&mut view, copies, buf_len));
    if !staged_ok || !worker.is_live() {
        copies.clear();
        cancel_pending_publishes(device_key, publishes);
        return;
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
                    offset: copy.layout.offset,
                    bytes_per_row: Some(copy.layout.bytes_per_row),
                    rows_per_image: Some(copy.layout.rows_per_image),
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
    let mut staged_len: usize = 0;
    let mut copies: Vec<StagedCopy<'_>> = Vec::new();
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
                flush_staged_batch(worker, device, queue, &mut staged_len, &mut copies, &mut publishes);
                upload_payload(worker, device, queue, payload);
                continue;
            }
            StagedHeadPlan::Invalid => {
                payload.cancel(device_key);
                continue;
            }
        };
        if !copies.is_empty() && staged_len.saturating_add(plan.estimated_bytes) > max_buf {
            flush_staged_batch(worker, device, queue, &mut staged_len, &mut copies, &mut publishes);
        }
        let staging_checkpoint = staged_len;
        let copies_checkpoint = copies.len();
        let mut ok = true;
        for level in plan.levels {
            if !worker.is_live() || !payload.is_alive() {
                ok = false;
                break;
            }
            let Some(layout) =
                reserve_staged_rows(&mut staged_len, level.bytes.len(), level.src_row_bytes, level.rows)
            else {
                ok = false;
                break;
            };
            copies.push(StagedCopy {
                texture: plan.texture.clone(),
                mip_level: level.mip_level,
                bytes: level.bytes,
                src_row_bytes: level.src_row_bytes,
                layout,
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
            rollback_staged_payload(&mut staged_len, &mut copies, staging_checkpoint, copies_checkpoint);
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
    flush_staged_batch(worker, device, queue, &mut staged_len, &mut copies, &mut publishes);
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

        if super::encode::should_use_per_mip_block(native_ok, multi_mip_ok, phys_base_w, phys_base_h, max_dim) { return StagedHeadPlan::Oversized; }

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
        LevelCheck, MAX_BATCH_STAGING_BYTES, STAGING_SLICE_ALIGN, StagedLayout,
        accumulate_staged_level, checked_align_up, max_batch_buffer_cap,
        precheck_block_fallback_level, reserve_staged_rows, rollback_staged_payload,
        stage_planned_level, write_staged_rows,
    };

    /// Regression test (#6505): cancelling a payload between mip levels rolls back both its
    /// reserved staging bytes and queued copy descriptors while preserving earlier payloads.
    #[test]
    fn mid_mip_cancellation_rolls_back_staged_copies_and_bytes() {
        let mut staged_len = 0usize;
        let mut copies: Vec<(&'static str, u32, StagedLayout)> = Vec::new();

        // Payload A reserves 2 mip levels successfully (odd row count creates a 512-byte gap).
        let a0 = reserve_staged_rows(&mut staged_len, 48, 16, 3).expect("stage a0");
        assert_eq!((a0.offset, a0.bytes_per_row, a0.rows_per_image), (0, 256, 3));
        copies.push(("tex_a", 0, a0));
        let a1 = reserve_staged_rows(&mut staged_len, 512, 256, 2).expect("stage a1");
        assert_eq!((a1.offset, a1.bytes_per_row, a1.rows_per_image), (1024, 256, 2));
        copies.push(("tex_a", 1, a1));
        let staging_cp = staged_len;
        let copies_cp = copies.len();

        // Payload B reserves mip 0, then cancels before mip 1 -> must roll back completely!
        let b0 = reserve_staged_rows(&mut staged_len, 64, 16, 4).expect("stage b0");
        copies.push(("tex_b_destroyed", 0, b0));
        rollback_staged_payload(&mut staged_len, &mut copies, staging_cp, copies_cp);

        assert_eq!(staged_len, staging_cp);
        assert_eq!(copies.len(), 2);
        assert!(copies.iter().all(|&(name, _, _)| name == "tex_a"));

        // Direct writes zero-fill inter-slice alignment gaps and row padding without relying on
        // zero-initialized mapped GPU memory, and copy already-aligned slices contiguously.
        let mut mapped = vec![0xEEu8; staged_len];
        let mut cursor = 0usize;
        assert!(write_staged_rows(&mut mapped, &mut cursor, a0, &[1u8; 48], 16));
        assert_eq!(cursor, 768);
        assert!(write_staged_rows(&mut mapped, &mut cursor, a1, &[2u8; 512], 256));
        assert_eq!(cursor, staged_len);
        for r in 0..3 {
            let base = r * 256;
            assert!(mapped[base..base + 16].iter().all(|&b| b == 1));
            assert!(mapped[base + 16..base + 256].iter().all(|&b| b == 0));
        }
        assert!(mapped[768..1024].iter().all(|&b| b == 0));
        assert!(mapped[1024..1536].iter().all(|&b| b == 2));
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

        // `reserve_staged_rows` rejects zero dims, short slices, and overflow without mutating.
        let mut cursor = 7usize;
        assert_eq!(reserve_staged_rows(&mut cursor, 64, 0, 4), None);
        assert_eq!(reserve_staged_rows(&mut cursor, 64, 16, 0), None);
        assert_eq!(reserve_staged_rows(&mut cursor, 63, 16, 4), None);
        assert_eq!(reserve_staged_rows(&mut cursor, 0, usize::MAX / 2 + 1, 2), None);
        assert_eq!(reserve_staged_rows(&mut cursor, 0, usize::MAX, 1), None);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(reserve_staged_rows(&mut cursor, 0, 1, u32::MAX as usize + 1), None);
        assert_eq!(cursor, 7);

        // `write_staged_rows` rejects backwards offsets, bad strides, short src/dst without writing.
        let mut dst = vec![0xAAu8; 512];
        let mut wcur = 256usize;
        let bad_cases = [
            (StagedLayout { offset: 0, bytes_per_row: 256, rows_per_image: 1 }, 16),
            (StagedLayout { offset: 256, bytes_per_row: 256, rows_per_image: 0 }, 16),
            (StagedLayout { offset: 256, bytes_per_row: 256, rows_per_image: 1 }, 0),
            (StagedLayout { offset: 256, bytes_per_row: 256, rows_per_image: 1 }, 300),
            (StagedLayout { offset: 256, bytes_per_row: 256, rows_per_image: 2 }, 16),
            (StagedLayout { offset: u64::MAX, bytes_per_row: 256, rows_per_image: 1 }, 16),
        ];
        for (layout, row_bytes) in bad_cases {
            assert!(!write_staged_rows(&mut dst, &mut wcur, layout, &[0u8; 512], row_bytes));
        }
        let ok_layout = StagedLayout { offset: 256, bytes_per_row: 256, rows_per_image: 1 };
        assert!(!write_staged_rows(&mut dst, &mut wcur, ok_layout, &[0u8; 15], 16));
        assert_eq!(wcur, 256);
        assert!(dst.iter().all(|&b| b == 0xAA));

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