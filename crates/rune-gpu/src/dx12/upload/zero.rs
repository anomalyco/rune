//! Zero-initialization helpers for recycled DX12 placed `DEFAULT` buffers and non-RT/DS textures,
//! plus explicit copy-backed buffer clears and full-subresource texture clears when no RTV/DSV
//! descriptor exists.
//!
//! Copies source from the shared `256 KiB` `DEFAULT` VRAM buffer owned by [`UploadRing`], which is
//! explicitly zero-initialized once via an `UPLOAD -> DEFAULT` `CopyBufferRegion` and
//! `COPY_DEST -> COPY_SOURCE` barrier before its first GPU read and then used read-only
//! (eliminating steady-state CPU write-combined `memset(0)` and `UploadRing` slab churn). An
//! `UploadRing` fallback is used only for pathological rows wider than `256 KiB` or oversized
//! depth/stencil planes that D3D12 requires copying as a single full subresource.

#![allow(unsafe_code)]

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dx12::command::{LazyInitShadow, RetainedResources};
use crate::dx12::{Dx12Error, borrow_interface_temporarily};
use crate::types;
use crate::win_com::DXGI_FORMAT;
use crate::win_com::d3d12::*;

use super::{
    Dx12Buffer, Dx12Texture, UploadRing, UploadSlice, is_full_subresource_slice,
    resolve_dx12_texture_copy, resolve_texture_copy_plane, subsampled_mip_extent,
};

/// Size in bytes of the shared once-zero-initialized `DEFAULT` zero buffer (`256 KiB`).
pub(super) const ZERO_BUFFER_CHUNK: u64 = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ZeroStripPlan {
    strip_block_rows: u32,
    strip_depth: u32,
    /// `0` when served from the shared `DEFAULT` zero buffer; non-zero when a fallback
    /// `UploadRing` slice of this byte size is required instead.
    upload_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ZeroStrip {
    dst_y: u32,
    height: u32,
    dst_z: u32,
    depth: u32,
}

impl ZeroStripPlan {
    fn for_each_strip(
        self,
        height_blocks: u32,
        block_height: u32,
        depth: u32,
        mut emit: impl FnMut(ZeroStrip),
    ) -> u32 {
        let mut emitted = 0u32;
        let mut z = 0;
        while z < depth {
            let z_count = (depth - z).min(self.strip_depth);
            let mut y_block = 0;
            while y_block < height_blocks {
                let rows = (height_blocks - y_block).min(self.strip_block_rows);
                emit(ZeroStrip {
                    dst_y: y_block * block_height,
                    height: rows * block_height,
                    dst_z: z,
                    depth: z_count,
                });
                y_block += rows;
                emitted = emitted.saturating_add(1);
            }
            z += z_count;
        }
        emitted
    }
}

/// Computes strip block-row height, depth slices per copy, and optional fallback `UploadRing` byte
/// size (`0` when the shared `chunk`-byte `DEFAULT` zero buffer suffices).
///
/// Returns `None` for empty subresources (`row_pitch == 0`, `height_blocks == 0`, or `depth == 0`).
/// When `requires_full_subresource` is set (depth/stencil planes), oversized subresources are not
/// split so the caller issues one full-subresource `CopyTextureRegion`. `row_align` rounds
/// multi-strip `strip_block_rows` down to a multiple of `row_align` (e.g. `2` for 4:2:0 luma
/// planes so every strip start and height stays even).
fn plan_zero_strips(
    row_pitch: u32,
    height_blocks: u32,
    depth: u32,
    total_bytes: u64,
    row_align: u32,
    requires_full_subresource: bool,
    chunk: u64,
) -> Option<ZeroStripPlan> {
    if row_pitch == 0 || height_blocks == 0 || depth == 0 {
        return None;
    }
    if total_bytes <= chunk {
        return Some(ZeroStripPlan {
            strip_block_rows: height_blocks,
            strip_depth: depth,
            upload_bytes: 0,
        });
    }
    if requires_full_subresource {
        return Some(ZeroStripPlan {
            strip_block_rows: height_blocks,
            strip_depth: depth,
            upload_bytes: total_bytes,
        });
    }
    let row_bytes = u64::from(row_pitch);
    let slice_bytes = row_bytes * u64::from(height_blocks);
    if depth > 1 && slice_bytes <= chunk {
        let strip_depth = u32::try_from(chunk / slice_bytes).unwrap_or(u32::MAX).min(depth);
        return Some(ZeroStripPlan { strip_block_rows: height_blocks, strip_depth, upload_bytes: 0 });
    }
    let align = row_align.max(1);
    let min_strip_rows = align.min(height_blocks);
    let min_strip_bytes = row_bytes * u64::from(min_strip_rows);
    if min_strip_bytes <= chunk {
        let raw_rows = chunk / row_bytes;
        let align_u64 = u64::from(align);
        let aligned_rows = (raw_rows - (raw_rows % align_u64)).max(u64::from(min_strip_rows));
        let strip_block_rows = u32::try_from(aligned_rows).unwrap_or(u32::MAX).min(height_blocks);
        return Some(ZeroStripPlan { strip_block_rows, strip_depth: 1, upload_bytes: 0 });
    }
    Some(ZeroStripPlan {
        strip_block_rows: min_strip_rows,
        strip_depth: 1,
        upload_bytes: min_strip_bytes,
    })
}

enum ZeroCopySource {
    Shared(ID3D12Resource, Arc<AtomicBool>),
    Upload(UploadSlice),
}

/// Prepared zero copy for a single texture `(mip, layer, plane)` subresource.
pub(crate) struct PreparedZeroSubresource {
    pub(crate) subresource: u32,
    source: Option<ZeroCopySource>,
    format: DXGI_FORMAT,
    fp_width: u32,
    height_blocks: u32,
    block_height: u32,
    depth: u32,
    row_pitch: u32,
    plan: ZeroStripPlan,
}

#[inline]
fn retain_zero_buffer(retained: &mut RetainedResources, resource: ID3D12Resource) {
    if retained.raw_resources.last() != Some(&resource) {
        retained.raw_resources.push(resource);
    }
}

/// Emits the one-time `256 KiB` `UPLOAD -> DEFAULT` `CopyBufferRegion` and
/// `COPY_DEST -> COPY_SOURCE` barrier for `zero` on `list` when `needs_init` is still set and has
/// not already been staged in `shadow`.
///
/// Must be called on a preamble list preceding the first GPU read of `zero` under `submit_lock`.
/// `needs_init` is cleared only when `shadow` commits after `ExecuteCommandLists` succeeds, so an
/// aborted submission leaves `zero` uninitialized for the next submit. Returns `1` when a copy was
/// emitted and `0` otherwise.
pub(crate) fn init_zero_buffer_if_needed(
    device: &ID3D12Device,
    ring: &UploadRing,
    list: &ID3D12GraphicsCommandList,
    zero: &ID3D12Resource,
    needs_init: &Arc<AtomicBool>,
    shadow: &mut LazyInitShadow,
    retained: &mut RetainedResources,
) -> Result<u32, Dx12Error> {
    if !needs_init.load(Ordering::Acquire) || shadow.has_pending_zero_init(needs_init) {
        return Ok(0);
    }
    let mut slice = ring.alloc_upload_slice(device, ZERO_BUFFER_CHUNK, 4)?;
    slice.as_mut_slice().fill(0);
    // SAFETY: `zero` is a newly created `ZERO_BUFFER_CHUNK`-byte `DEFAULT` buffer in `COMMON`
    // state (implicitly promoted to `COPY_DEST` by this copy), and `slice` is a zero-filled
    // `UPLOAD` slice retained below until GPU fence completion.
    unsafe {
        list.CopyBufferRegion(
            zero,
            0,
            &slice.upload_ref.resource,
            slice.upload_ref.offset,
            ZERO_BUFFER_CHUNK,
        );
    }
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: `zero` outlives this synchronous `ResourceBarrier` call and is retained
                // below until GPU fence completion.
                pResource: unsafe { borrow_interface_temporarily(zero) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
            }),
        },
    };
    // SAFETY: `zero` is in `COPY_DEST` from the copy above; transitioning to `COPY_SOURCE` makes
    // the zero bytes visible to subsequent copies on this list and later lists in the same
    // `ExecuteCommandLists` call, after which D3D12 decays all buffer resources back to `COMMON`.
    unsafe { list.ResourceBarrier(&[barrier]) };
    retained.upload_slices.push(slice);
    retain_zero_buffer(retained, zero.clone());
    shadow.mark_zero_buffer_initialized(Arc::clone(needs_init));
    Ok(1)
}

fn for_each_zero_chunk(
    mut dst_offset: u64,
    mut remaining: u64,
    chunk: u64,
    mut emit: impl FnMut(u64, u64),
) -> u32 {
    debug_assert!(chunk > 0);
    let mut commands = 0u32;
    while remaining > 0 {
        let n = remaining.min(chunk);
        emit(dst_offset, n);
        dst_offset += n;
        remaining -= n;
        commands = commands.saturating_add(1);
    }
    commands
}

fn copy_zero_range(
    list: &ID3D12GraphicsCommandList,
    dst: &ID3D12Resource,
    dst_offset: u64,
    remaining: u64,
    src: &ID3D12Resource,
) -> u32 {
    for_each_zero_chunk(dst_offset, remaining, ZERO_BUFFER_CHUNK, |offset, len| {
        // SAFETY: `offset..offset + len` lies within `dst` (in `COPY_DEST`), and `src` is the
        // once-zero-initialized `ZERO_BUFFER_CHUNK`-byte `DEFAULT` buffer (either in `COPY_SOURCE`
        // after this submission's init barrier or in `COMMON` and implicitly promoted to
        // `COPY_SOURCE`, decaying back to `COMMON` at `ExecuteCommandLists`), retained until GPU
        // fence completion.
        unsafe { list.CopyBufferRegion(dst, offset, src, 0, len) };
    })
}

/// Acquires the shared `256 KiB` `DEFAULT` zero buffer for deferred recording on a command list.
/// Callers must retain the returned handle via [`copy_zero_buffer_range`] so `Dx12Queue::submit`
/// finds it in `RetainedResources::raw_resources` and emits [`init_zero_buffer_if_needed`] before
/// the first GPU read when still uninitialized.
pub(crate) fn acquire_zero_buffer(
    device: &ID3D12Device,
    ring: &UploadRing,
) -> Result<ID3D12Resource, Dx12Error> {
    ring.get_or_create_zero_buffer(device).map(|(zero, _)| zero)
}

/// Emits chunked `CopyBufferRegion` commands (up to `256 KiB` each) from `zero` into
/// `offset..offset + len` of `buffer` (already in `COPY_DEST` and bounds-checked by the caller),
/// retains `zero` (with `O(1)` tail dedup in `retained.raw_resources`) and `buffer` until GPU
/// completion, and returns the exact number of `CopyBufferRegion` commands emitted.
pub(crate) fn copy_zero_buffer_range(
    list: &ID3D12GraphicsCommandList,
    buffer: &Dx12Buffer,
    offset: u64,
    len: u64,
    zero: ID3D12Resource,
    retained: &mut RetainedResources,
) -> u32 {
    if len == 0 {
        return 0;
    }
    let commands = copy_zero_range(list, &buffer.resource, offset, len, &zero);
    retain_zero_buffer(retained, zero);
    retained.buffers.push(buffer.clone());
    commands
}

/// Returns `(prefix_len, covered_end, suffix_len)` of `0..aligned_size` left uncovered by
/// `dst_offset..dst_offset + size` (clamped to `aligned_size` without overflowing `u64`).
#[inline]
fn uncovered_buffer_spans(aligned_size: u64, dst_offset: u64, size: u64) -> (u64, u64, u64) {
    let prefix = dst_offset.min(aligned_size);
    let covered_end = dst_offset.saturating_add(size).min(aligned_size);
    (prefix, covered_end, aligned_size.saturating_sub(covered_end))
}

/// Zero-fills the uncovered prefix `0..dst_offset` and suffix `(dst_offset + size)..aligned_size`
/// of a `COPY_DEST` buffer `dst`, returning the number of `CopyBufferRegion` commands emitted
/// (including the one-time zero-buffer initialization copy when triggered).
pub(crate) fn zero_buffer_uncovered(
    device: &ID3D12Device,
    ring: &UploadRing,
    list: &ID3D12GraphicsCommandList,
    dst: &Dx12Buffer,
    dst_offset: u64,
    size: u64,
    shadow: &mut LazyInitShadow,
    retained: &mut RetainedResources,
) -> Result<u32, Dx12Error> {
    let (prefix, covered_end, suffix) = uncovered_buffer_spans(dst.aligned_size, dst_offset, size);
    if prefix == 0 && suffix == 0 {
        return Ok(0);
    }
    let (zero, needs_init) = ring.get_or_create_zero_buffer(device)?;
    let mut commands =
        init_zero_buffer_if_needed(device, ring, list, &zero, &needs_init, shadow, retained)?;
    commands = commands.saturating_add(copy_zero_range(list, &dst.resource, 0, prefix, &zero));
    commands =
        commands.saturating_add(copy_zero_range(list, &dst.resource, covered_end, suffix, &zero));
    retain_zero_buffer(retained, zero);
    Ok(commands)
}

/// Transitions and zero-fills the uncovered prefix and suffix of each recycled buffer's
/// `aligned_size` in `bufs` on `list` (treating `None` as no leading coverage and skipping buffers
/// already covered over `0..aligned_size`), acquiring and retaining the shared `DEFAULT` zero
/// buffer at most once per batch. Returns the number of `CopyBufferRegion` commands emitted
/// (including the one-time zero-buffer initialization copy when triggered).
pub(crate) fn zero_buffers_direct<'a>(
    device: &ID3D12Device,
    ring: &UploadRing,
    list: &ID3D12GraphicsCommandList,
    bufs: impl IntoIterator<Item = (&'a Dx12Buffer, Option<(u64, u64)>)>,
    shadow: &mut LazyInitShadow,
    retained: &mut RetainedResources,
) -> Result<u32, Dx12Error> {
    let mut commands = 0u32;
    let mut zero: Option<ID3D12Resource> = None;
    for (buf, covered) in bufs {
        let (cov_start, cov_len) = covered.map_or((0, 0), |(s, e)| (s, e.saturating_sub(s)));
        let (prefix, covered_end, suffix) =
            uncovered_buffer_spans(buf.aligned_size, cov_start, cov_len);
        if prefix == 0 && suffix == 0 {
            continue;
        }
        if zero.is_none() {
            let (res, needs_init) = ring.get_or_create_zero_buffer(device)?;
            commands = commands.saturating_add(init_zero_buffer_if_needed(
                device, ring, list, &res, &needs_init, shadow, retained,
            )?);
            zero = Some(res);
        }
        shadow.save_buf_state(buf);
        buf.transition_on(list, D3D12_RESOURCE_STATE_COPY_DEST);
        if let Some(src) = &zero {
            commands = commands.saturating_add(copy_zero_range(list, &buf.resource, 0, prefix, src));
            commands = commands.saturating_add(copy_zero_range(
                list, &buf.resource, covered_end, suffix, src,
            ));
        }
        retained.buffers.push(buf.clone());
    }
    if let Some(src) = zero {
        retain_zero_buffer(retained, src);
    }
    Ok(commands)
}

/// Expands `TextureAspect::All` into per-plane copy aspects for multi-planar and combined
/// depth-stencil formats; returns `[aspect]` for single-plane formats or explicit plane aspects.
pub(crate) fn zero_texture_aspects(
    format: types::TextureFormat,
    aspect: types::TextureAspect,
) -> ([types::TextureAspect; 2], usize) {
    use types::TextureAspect as Ta;
    if format.is_multi_planar_format() && aspect == Ta::All {
        ([Ta::Plane0, Ta::Plane1], 2)
    } else if format.has_depth_aspect() && format.has_stencil_aspect() && aspect == Ta::All {
        ([Ta::DepthOnly, Ta::StencilOnly], 2)
    } else {
        ([aspect, aspect], 1)
    }
}

/// Returns `true` when every tracked aspect and mip of a `NonRtDsTextures` descriptor resolves
/// through [`resolve_texture_copy_plane`] and can be zero-initialized via `CopyTextureRegion`
/// without an RTV/DSV descriptor (formats such as `Depth24Plus` and `Depth24PlusStencil8` fail
/// depth-plane buffer copies and fall back to OS-zeroed committed allocations instead).
pub(crate) fn can_zero_via_copy(
    format: types::TextureFormat,
    raw_res_format: DXGI_FORMAT,
    dimension: types::TextureDimension,
    size: types::Extent3d,
    mips: u32,
    sample_count: u32,
) -> bool {
    if sample_count != 1 {
        return false;
    }
    let (aspects, len) = zero_texture_aspects(format, types::TextureAspect::All);
    aspects[..len].iter().all(|&aspect| {
        resolve_texture_copy_plane(format, raw_res_format, 0, aspect).is_ok_and(|r| {
            !format.is_multi_planar_format()
                || (0..mips).all(|m| {
                    subsampled_mip_extent(format, size.mip_level_size(m, dimension), r.subsampling, "").is_ok()
                })
        })
    })
}

/// Prepares a 256-byte-row-pitched strip zero-copy plan covering `(mip, layer, aspect)` of
/// `texture` (block-padding small BC mips to full blocks), backed by the shared `256 KiB`
/// `DEFAULT` zero buffer when a strip fits and falling back to a 512-byte-aligned `UploadRing`
/// slice otherwise.
pub(crate) fn prepare_zero_texture_subresource(
    device: &ID3D12Device,
    ring: &UploadRing,
    texture: &Dx12Texture,
    mip: u32,
    layer: u32,
    aspect: types::TextureAspect,
) -> Result<PreparedZeroSubresource, Dx12Error> {
    if texture.sample_count != 1 {
        return Err(Dx12Error::InvalidArgument(
            "cannot zero-copy a multisampled texture subresource".into(),
        ));
    }
    let layer = if texture.dimension == types::TextureDimension::D3 { 0 } else { layer };
    let resolved = resolve_dx12_texture_copy(texture, aspect)?;
    let mip_ext = resolved.mip_extent(texture, mip)?;
    let (bw, bh) = resolved.block_dim;
    let width_blocks = mip_ext.width.div_ceil(bw);
    let height_blocks = mip_ext.height.div_ceil(bh);
    let fp_width = width_blocks
        .checked_mul(bw)
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture footprint width overflow".into()))?;
    let _fp_height = height_blocks
        .checked_mul(bh)
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture footprint height overflow".into()))?;
    let fp_depth =
        if texture.dimension == types::TextureDimension::D3 { mip_ext.depth_or_array_layers } else { 1 };
    let dense_row = width_blocks
        .checked_mul(resolved.bytes_per_block)
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture row size overflow".into()))?;
    let pitch_mask = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1;
    let row_pitch = dense_row
        .checked_add(pitch_mask)
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture row pitch overflow".into()))?
        & !pitch_mask;
    let total_bytes = u64::from(row_pitch)
        .checked_mul(u64::from(height_blocks))
        .and_then(|v| v.checked_mul(u64::from(fp_depth)))
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture byte size overflow".into()))?;
    let subresource = texture.calc_subresource_plane(mip, layer, resolved.plane);
    let row_align = if texture.format.is_multi_planar_format() && resolved.plane == 0 { 2 } else { 1 };
    let Some(plan) = plan_zero_strips(
        row_pitch,
        height_blocks,
        fp_depth,
        total_bytes,
        row_align,
        resolved.requires_full_subresource,
        ZERO_BUFFER_CHUNK,
    ) else {
        return Ok(PreparedZeroSubresource {
            subresource,
            source: None,
            format: resolved.footprint_format,
            fp_width,
            height_blocks,
            block_height: bh,
            depth: fp_depth,
            row_pitch,
            plan: ZeroStripPlan { strip_block_rows: 0, strip_depth: 0, upload_bytes: 0 },
        });
    };
    let source = if plan.upload_bytes == 0 {
        let (res, needs_init) = ring.get_or_create_zero_buffer(device)?;
        ZeroCopySource::Shared(res, needs_init)
    } else {
        let mut slice = ring.alloc_upload_slice(
            device,
            plan.upload_bytes,
            u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT),
        )?;
        slice.as_mut_slice().fill(0);
        ZeroCopySource::Upload(slice)
    };
    Ok(PreparedZeroSubresource {
        subresource,
        source: Some(source),
        format: resolved.footprint_format,
        fp_width,
        height_blocks,
        block_height: bh,
        depth: fp_depth,
        row_pitch,
        plan,
    })
}

/// Emits full-subresource `CopyTextureRegion` strip(s) from `prepared` into `texture` (already in
/// `COPY_DEST`), retains both the zero source and `texture` until GPU completion, and returns the
/// number of `CopyTextureRegion` commands emitted.
pub(crate) fn copy_prepared_zero_subresource(
    list: &ID3D12GraphicsCommandList,
    texture: &Dx12Texture,
    prepared: PreparedZeroSubresource,
    retained: &mut RetainedResources,
) -> u32 {
    let Some(source) = prepared.source else {
        return 0;
    };
    let (src_res, src_offset) = match &source {
        ZeroCopySource::Shared(res, _) => (res, 0),
        ZeroCopySource::Upload(slice) => (&slice.upload_ref.resource, slice.upload_ref.offset),
    };
    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: `texture` outlives this call and is retained until GPU fence completion.
        pResource: unsafe { borrow_interface_temporarily(&texture.resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: prepared.subresource },
    };
    let emitted = prepared.plan.for_each_strip(
        prepared.height_blocks,
        prepared.block_height,
        prepared.depth,
        |strip| {
            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: `src_res` stays owned by `source` across this loop and is retained below
                // until GPU fence completion.
                pResource: unsafe { borrow_interface_temporarily(src_res) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: src_offset,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: prepared.format,
                            Width: prepared.fp_width,
                            Height: strip.height,
                            Depth: strip.depth,
                            RowPitch: prepared.row_pitch,
                        },
                    },
                },
            };
            // SAFETY: validated 256-byte-row-pitched copy from a 512-byte-aligned zeroed source
            // (either offset `0` of the once-zero-initialized `DEFAULT` buffer, in `COPY_SOURCE`
            // after this submission's init barrier or in `COMMON` and implicitly promoted to
            // `COPY_SOURCE`, or a zero-filled `UPLOAD` slice) into `COPY_DEST`. `strip.dst_y` and
            // `strip.height` cannot overflow `u32` because `height_blocks * bh` was checked in
            // `prepare_zero_texture_subresource`.
            unsafe {
                list.CopyTextureRegion(&dst_loc, 0, strip.dst_y, strip.dst_z, &src_loc, None);
            }
        },
    );
    match source {
        ZeroCopySource::Shared(res, _) => retain_zero_buffer(retained, res),
        ZeroCopySource::Upload(slice) => retained.upload_slices.push(slice),
    }
    retained.textures.push(texture.clone());
    emitted
}

/// Transitions and zero-fills the uninitialized plane(s) of `(mip, layer)` on a texture without
/// an RTV/DSV clear view using `CopyTextureRegion` copies, returning the total number of copy
/// commands emitted (including the one-time zero-buffer initialization copy when triggered).
pub(crate) fn emit_non_rtds_zero_subresource(
    device: &ID3D12Device,
    ring: &UploadRing,
    list: &ID3D12GraphicsCommandList,
    texture: &Dx12Texture,
    mip: u32,
    layer: u32,
    dsv_flags: D3D12_CLEAR_FLAGS,
    shadow: &mut LazyInitShadow,
    retained: &mut RetainedResources,
) -> Result<u32, Dx12Error> {
    use types::TextureAspect as Ta;
    let (aspects, len) = if texture.format.is_multi_planar_format() {
        ([Ta::Plane0, Ta::Plane1], 2)
    } else if texture.format.has_depth_aspect() && texture.format.has_stencil_aspect() {
        let mut out = [Ta::All; 2];
        let mut n = 0;
        if (dsv_flags.0 & D3D12_CLEAR_FLAG_DEPTH.0) != 0 {
            out[n] = Ta::DepthOnly;
            n += 1;
        }
        if (dsv_flags.0 & D3D12_CLEAR_FLAG_STENCIL.0) != 0 {
            out[n] = Ta::StencilOnly;
            n += 1;
        }
        (out, n)
    } else {
        ([Ta::All, Ta::All], 1)
    };
    if len == 0 {
        return Ok(0);
    }
    let mut prepared: [Option<PreparedZeroSubresource>; 2] = [None, None];
    for (slot, &aspect) in prepared.iter_mut().zip(&aspects[..len]) {
        *slot = Some(prepare_zero_texture_subresource(device, ring, texture, mip, layer, aspect)?);
    }
    let mut commands = 0u32;
    for item in prepared.iter().flatten() {
        if let Some(ZeroCopySource::Shared(zero, needs_init)) = &item.source {
            commands = commands.saturating_add(init_zero_buffer_if_needed(
                device, ring, list, zero, needs_init, shadow, retained,
            )?);
        }
    }
    shadow.save_tex_state(texture);
    for item in prepared.into_iter().flatten() {
        texture.transition_subresource_on(list, item.subresource, D3D12_RESOURCE_STATE_COPY_DEST);
        commands =
            commands.saturating_add(copy_prepared_zero_subresource(list, texture, item, retained));
    }
    Ok(commands)
}

/// Returns `true` when overwriting `(origin, size)` of `mip_ext` on a non-RT/DS color texture
/// completely replaces every tracked plane of the subresource, so lazy zero-init can be skipped.
#[inline]
pub(crate) fn can_skip_non_rtds_init(
    dst: &Dx12Texture,
    all_planes: bool,
    mip_ext: types::Extent3d,
    origin: types::Origin3d,
    size: types::Extent3d,
) -> bool {
    !dst.usage.contains(types::TextureUsages::RENDER_ATTACHMENT)
        && !dst.format.has_depth_aspect()
        && !dst.format.has_stencil_aspect()
        && (!dst.format.is_multi_planar_format() || all_planes)
        && is_full_subresource_slice(dst.dimension, mip_ext, origin, size)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::dx12::command::LazyInitShadow;

    use super::{
        ZERO_BUFFER_CHUNK, ZeroStrip, ZeroStripPlan, for_each_zero_chunk, plan_zero_strips,
        uncovered_buffer_spans,
    };

    fn collect_strips(plan: ZeroStripPlan, height_blocks: u32, bh: u32, depth: u32) -> Vec<ZeroStrip> {
        let mut out = Vec::new();
        let emitted = plan.for_each_strip(height_blocks, bh, depth, |s| out.push(s));
        assert_eq!(emitted as usize, out.len());
        out
    }

    fn plan(
        row_pitch: u32,
        height_blocks: u32,
        depth: u32,
        row_align: u32,
        requires_full: bool,
    ) -> Option<ZeroStripPlan> {
        let total = u64::from(row_pitch) * u64::from(height_blocks) * u64::from(depth);
        plan_zero_strips(row_pitch, height_blocks, depth, total, row_align, requires_full, ZERO_BUFFER_CHUNK)
    }

    #[test]
    fn zero_strip_plan_covers_small_exact_and_normal_rgba8() {
        // 1x1 RGBA8 -> single shared copy.
        let small = plan(256, 1, 1, 1, false).expect("1x1");
        assert_eq!(small, ZeroStripPlan { strip_block_rows: 1, strip_depth: 1, upload_bytes: 0 });
        assert_eq!(collect_strips(small, 1, 1, 1), vec![ZeroStrip { dst_y: 0, height: 1, dst_z: 0, depth: 1 }]);

        // Exact 256 KiB multiple (1024x64 RGBA8 -> 1 copy; 1024x128 -> 2 equal copies).
        let exact1 = plan(4096, 64, 1, 1, false).expect("exact 256 KiB");
        assert_eq!(exact1, ZeroStripPlan { strip_block_rows: 64, strip_depth: 1, upload_bytes: 0 });
        let exact2 = plan(4096, 128, 1, 1, false).expect("exact 512 KiB");
        assert_eq!(exact2, ZeroStripPlan { strip_block_rows: 64, strip_depth: 1, upload_bytes: 0 });
        assert_eq!(
            collect_strips(exact2, 128, 1, 1),
            vec![
                ZeroStrip { dst_y: 0, height: 64, dst_z: 0, depth: 1 },
                ZeroStrip { dst_y: 64, height: 64, dst_z: 0, depth: 1 },
            ],
        );

        // 1920x1080 RGBA8 (row_pitch = 7680): 31 strips of 34 rows + 1 strip of 26 rows = 1080.
        let hd = plan(7680, 1080, 1, 1, false).expect("1080p");
        assert_eq!(hd, ZeroStripPlan { strip_block_rows: 34, strip_depth: 1, upload_bytes: 0 });
        let strips = collect_strips(hd, 1080, 1, 1);
        assert_eq!(strips.len(), 32);
        assert_eq!(strips[0], ZeroStrip { dst_y: 0, height: 34, dst_z: 0, depth: 1 });
        assert_eq!(strips[31], ZeroStrip { dst_y: 1054, height: 26, dst_z: 0, depth: 1 });
    }

    #[test]
    fn zero_strip_plan_handles_bc7_and_non_multiple_of_4_mips() {
        // 1024x1024 BC7 (bw=bh=4, 256x256 blocks, row_pitch=4096): 4 strips of 64 block rows (256 px).
        let bc = plan(4096, 256, 1, 1, false).expect("bc7");
        assert_eq!(bc, ZeroStripPlan { strip_block_rows: 64, strip_depth: 1, upload_bytes: 0 });
        assert_eq!(
            collect_strips(bc, 256, 4, 1),
            vec![
                ZeroStrip { dst_y: 0, height: 256, dst_z: 0, depth: 1 },
                ZeroStrip { dst_y: 256, height: 256, dst_z: 0, depth: 1 },
                ZeroStrip { dst_y: 512, height: 256, dst_z: 0, depth: 1 },
                ZeroStrip { dst_y: 768, height: 256, dst_z: 0, depth: 1 },
            ],
        );

        // Non-multiple-of-4 BC7 mip 5x5 -> 2x2 blocks, padded to 8 px in a single strip.
        let mip = plan(256, 2, 1, 1, false).expect("bc7 5x5");
        assert_eq!(collect_strips(mip, 2, 4, 1), vec![ZeroStrip { dst_y: 0, height: 8, dst_z: 0, depth: 1 }]);

        // Non-multiple-of-4 multi-strip BC7 (257 block rows): trailing 1-block (4 px) strip at y=1024.
        let tail = plan(4096, 257, 1, 1, false).expect("bc7 tail");
        let strips = collect_strips(tail, 257, 4, 1);
        assert_eq!(strips.len(), 5);
        assert_eq!(strips[4], ZeroStrip { dst_y: 1024, height: 4, dst_z: 0, depth: 1 });
    }

    #[test]
    fn zero_strip_plan_handles_3d_planar_depth_and_wide_row_fallback() {
        // 3D fitting within one 256 KiB chunk: 1 copy covering all 8 slices.
        let vol_small = plan(256, 64, 8, 1, false).expect("3d small");
        assert_eq!(
            collect_strips(vol_small, 64, 1, 8),
            vec![ZeroStrip { dst_y: 0, height: 64, dst_z: 0, depth: 8 }],
        );

        // 3D where each 64 KiB slice fits: batch 4 slices per copy across 10 slices.
        let vol_med = plan(512, 128, 10, 1, false).expect("3d med");
        assert_eq!(vol_med, ZeroStripPlan { strip_block_rows: 128, strip_depth: 4, upload_bytes: 0 });
        assert_eq!(
            collect_strips(vol_med, 128, 1, 10),
            vec![
                ZeroStrip { dst_y: 0, height: 128, dst_z: 0, depth: 4 },
                ZeroStrip { dst_y: 0, height: 128, dst_z: 4, depth: 4 },
                ZeroStrip { dst_y: 0, height: 128, dst_z: 8, depth: 2 },
            ],
        );

        // 3D where a single slice exceeds 256 KiB: strip per depth slice.
        let vol_big = plan(4096, 128, 2, 1, false).expect("3d big");
        assert_eq!(vol_big, ZeroStripPlan { strip_block_rows: 64, strip_depth: 1, upload_bytes: 0 });
        assert_eq!(
            collect_strips(vol_big, 128, 1, 2),
            vec![
                ZeroStrip { dst_y: 0, height: 64, dst_z: 0, depth: 1 },
                ZeroStrip { dst_y: 64, height: 64, dst_z: 0, depth: 1 },
                ZeroStrip { dst_y: 0, height: 64, dst_z: 1, depth: 1 },
                ZeroStrip { dst_y: 64, height: 64, dst_z: 1, depth: 1 },
            ],
        );

        // Multi-planar 4:2:0 luma plane (row_align = 2): 262144 / 768 = 341 rounds down to 340.
        let nv12 = plan(768, 1080, 1, 2, false).expect("nv12 luma");
        assert_eq!(nv12, ZeroStripPlan { strip_block_rows: 340, strip_depth: 1, upload_bytes: 0 });
        let nv12_strips = collect_strips(nv12, 1080, 1, 1);
        assert!(nv12_strips.iter().all(|s| s.dst_y % 2 == 0 && s.height % 2 == 0));

        // Depth/stencil full-subresource constraint: shared when <= 256 KiB, full upload otherwise.
        let ds_small = plan(256, 64, 1, 1, true).expect("ds small");
        assert_eq!(ds_small, ZeroStripPlan { strip_block_rows: 64, strip_depth: 1, upload_bytes: 0 });
        let ds_large = plan(2048, 512, 1, 1, true).expect("ds large");
        assert_eq!(ds_large, ZeroStripPlan { strip_block_rows: 512, strip_depth: 1, upload_bytes: 1_048_576 });

        // Pathological row_pitch > 256 KiB: allocate 1 row and reuse across every row and slice.
        let wide = plan(327_680, 3, 2, 1, false).expect("wide row");
        assert_eq!(wide, ZeroStripPlan { strip_block_rows: 1, strip_depth: 1, upload_bytes: 327_680 });
        assert_eq!(collect_strips(wide, 3, 1, 2).len(), 6);

        // 8192x8192 RGBA8 (row_pitch = 32768): 8 rows per 256 KiB strip -> 1024 emitted copies.
        let huge = plan(32_768, 8192, 1, 1, false).expect("8k");
        assert_eq!(huge, ZeroStripPlan { strip_block_rows: 8, strip_depth: 1, upload_bytes: 0 });
        assert_eq!(huge.for_each_strip(8192, 1, 1, |_| {}), 1024);

        // Empty subresources produce no strips.
        assert_eq!(plan(0, 4, 1, 1, false), None);
        assert_eq!(plan(256, 0, 1, 1, false), None);
        assert_eq!(plan(256, 4, 0, 1, false), None);
    }

    #[test]
    fn zero_buffer_init_shadow_commits_and_rolls_back() {
        let flag = Arc::new(AtomicBool::new(true));
        let other = Arc::new(AtomicBool::new(true));
        let mut owner = LazyInitShadow::default();
        {
            let mut shadow = owner.begin();
            assert!(!shadow.has_pending_zero_init(&flag));
            shadow.mark_zero_buffer_initialized(Arc::clone(&flag));
            assert!(shadow.has_pending_zero_init(&flag));
            assert!(!shadow.has_pending_zero_init(&other));
        }
        assert!(flag.load(Ordering::Acquire), "uncommitted drop must preserve needs_init");

        let mut shadow = owner.begin();
        shadow.mark_zero_buffer_initialized(Arc::clone(&flag));
        let committed = shadow.commit().expect("committed flag");
        assert!(Arc::ptr_eq(&committed, &flag));
        assert!(!flag.load(Ordering::Acquire), "commit must clear needs_init");
        assert!(other.load(Ordering::Acquire), "commit must not touch distinct slot flag");
        drop(owner.begin());
    }

    #[test]
    fn zero_buffer_chunks_split_ranges_and_count_copies() {
        let collect = |offset: u64, len: u64| {
            let mut out = Vec::new();
            let count = for_each_zero_chunk(offset, len, ZERO_BUFFER_CHUNK, |o, n| out.push((o, n)));
            assert_eq!(count as usize, out.len());
            out
        };

        assert!(collect(0, 0).is_empty());
        assert!(collect(128, 0).is_empty());
        assert_eq!(collect(4, 8), vec![(4, 8)]);
        assert_eq!(collect(u64::MAX - 4, 4), vec![(u64::MAX - 4, 4)]);
        assert_eq!(collect(0, ZERO_BUFFER_CHUNK - 1), vec![(0, ZERO_BUFFER_CHUNK - 1)]);
        assert_eq!(collect(16, ZERO_BUFFER_CHUNK), vec![(16, ZERO_BUFFER_CHUNK)]);
        assert_eq!(
            collect(64, ZERO_BUFFER_CHUNK + 1),
            vec![(64, ZERO_BUFFER_CHUNK), (64 + ZERO_BUFFER_CHUNK, 1)],
        );
        assert_eq!(
            collect(0, 2 * ZERO_BUFFER_CHUNK),
            vec![(0, ZERO_BUFFER_CHUNK), (ZERO_BUFFER_CHUNK, ZERO_BUFFER_CHUNK)],
        );

        // 128 MiB spans 512 contiguous 256 KiB CopyBufferRegion commands.
        let chunks = collect(4096, 128 * 1024 * 1024);
        assert_eq!(chunks.len(), 512);
        assert_eq!(chunks[0], (4096, ZERO_BUFFER_CHUNK));
        assert_eq!(chunks[511], (4096 + 511 * ZERO_BUFFER_CHUNK, ZERO_BUFFER_CHUNK));
        assert!(chunks.iter().all(|&(_, n)| n == ZERO_BUFFER_CHUNK));
    }

    #[test]
    fn uncovered_buffer_spans_clamp_full_partial_and_overflow() {
        assert_eq!(uncovered_buffer_spans(0, 0, 0), (0, 0, 0));
        assert_eq!(uncovered_buffer_spans(256, 0, 0), (0, 0, 256));
        assert_eq!(uncovered_buffer_spans(256, 0, 256), (0, 256, 0));
        assert_eq!(uncovered_buffer_spans(256, 0, 512), (0, 256, 0));
        assert_eq!(uncovered_buffer_spans(256, 0, 64), (0, 64, 192));
        assert_eq!(uncovered_buffer_spans(2048, 64, 960), (64, 1024, 1024));
        assert_eq!(uncovered_buffer_spans(256, 512, 64), (256, 256, 0));
        assert_eq!(uncovered_buffer_spans(256, u64::MAX, 16), (256, 256, 0));
        assert_eq!(uncovered_buffer_spans(u64::MAX, 0, u64::MAX), (0, u64::MAX, 0));
    }
}
