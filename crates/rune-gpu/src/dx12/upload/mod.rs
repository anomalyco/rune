//! Zero-`gpu-allocator` DX12 memory manager:
//! - Persistently mapped committed `UPLOAD` / `READBACK` buffers (mapped once at creation)
//! - 2 MiB persistently mapped `UploadRing` slabs pinned by RAII `UploadSlice` leases
//! - Legacy-Intel-safe 4 MiB linear first-fit coalescing placed `DEFAULT` heaps
//!   with committed fallback on legacy Intel UMA

#![allow(unsafe_code)]

mod resource;
mod ring;
#[cfg(test)]
mod ring_tests;
mod texture;
mod validate;
mod zero;

pub use resource::Dx12Buffer;
pub(crate) use ring::UploadSlabPin;
pub use ring::{UploadRef, UploadRing, UploadRingStats, UploadSlice};
pub use texture::{Dx12Sampler, Dx12Texture, Dx12TextureView};
pub(crate) use zero::{
    acquire_zero_buffer, can_skip_non_rtds_init, can_zero_via_copy, copy_prepared_zero_subresource,
    copy_zero_buffer_range, emit_non_rtds_zero_subresource, init_zero_buffer_if_needed,
    prepare_zero_texture_subresource, zero_buffer_uncovered, zero_buffers_direct,
    zero_texture_aspects,
};

use std::ops::Range;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::types;
use crate::win_com::d3d12::*;
use crate::win_com::dxgi::*;

use super::{Dx12Error, map_texture_format};

/// 4 MiB block size for placed `DEFAULT` VRAM heaps.
pub const DEFAULT_HEAP_BLOCK_SIZE: u64 = 4 * 1024 * 1024;
pub(crate) const PLACED_MAX_RESOURCE_SIZE: u64 = DEFAULT_HEAP_BLOCK_SIZE / 2;

/// Rounds `offset` up to the next multiple of `align` (treating `align <= 1` as `1`), supporting
/// both power-of-two and non-power-of-two alignments without overflowing `u64`.
#[inline]
pub(crate) const fn align_up(offset: u64, align: u64) -> Option<u64> {
    if align <= 1 {
        return Some(offset);
    }
    if align.is_power_of_two() {
        let Some(v) = offset.checked_add(align - 1) else { return None };
        Some(v & !(align - 1))
    } else {
        let rem = offset % align;
        if rem == 0 { Some(offset) } else { offset.checked_add(align - rem) }
    }
}

/// Returns `true` when a `DEFAULT` resource with `size_in_bytes` and `alignment` fits inside a
/// 64 KiB-aligned 4 MiB placed block; larger or 4 MiB-aligned MSAA resources fall back to
/// `CreateCommittedResource`.
#[inline]
pub(crate) const fn can_place_in_default_block(size_in_bytes: u64, alignment: u64) -> bool {
    size_in_bytes > 0
        && size_in_bytes <= PLACED_MAX_RESOURCE_SIZE
        && alignment <= (D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum HeapClass {
    Buffers,
    NonRtDsTextures,
    RtDsTextures,
}

impl HeapClass {
    fn heap_flags(self) -> D3D12_HEAP_FLAGS {
        match self {
            Self::Buffers => D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            Self::NonRtDsTextures => D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
            Self::RtDsTextures => D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES,
        }
    }
}

/// One 4 MiB `ID3D12Heap` managed by a linear first-fit coalescing free-list suballocator.
struct PlacedBlock<H = ID3D12Heap> {
    heap: H,
    free: Vec<Range<u64>>,
    live_bytes: u64,
    virgin_cursor: u64,
}

impl PlacedBlock {
    fn new(device: &ID3D12Device, class: HeapClass, size: u64) -> Result<Self, Dx12Error> {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: size,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: class.heap_flags(),
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: valid 4 MiB `DEFAULT` heap descriptor.
        unsafe { device.CreateHeap(&desc, &mut heap) }
            .map_err(|e| Dx12Error::from_win("CreateHeap(DEFAULT 4MiB)", &e))?;
        let heap = heap.ok_or_else(|| Dx12Error::OutOfMemory("CreateHeap returned null".into()))?;
        Ok(Self { heap, free: vec![0..size], live_bytes: 0, virgin_cursor: 0 })
    }
}

impl<H> PlacedBlock<H> {
    #[cfg(test)]
    fn with_heap(heap: H, size: u64) -> Self {
        Self { heap, free: vec![0..size], live_bytes: 0, virgin_cursor: 0 }
    }

    fn alloc(&mut self, size: u64, align: u64) -> Option<(Range<u64>, bool)> {
        for i in 0..self.free.len() {
            let r = self.free[i].clone();
            let aligned = align_up(r.start, align)?;
            let end = aligned.checked_add(size)?;
            if end <= r.end {
                let prefix = r.start..aligned;
                let suffix = end..r.end;
                self.free.remove(i);
                let mut insert_at = i;
                if prefix.start < prefix.end {
                    self.free.insert(insert_at, prefix);
                    insert_at += 1;
                }
                if suffix.start < suffix.end {
                    self.free.insert(insert_at, suffix);
                }
                self.live_bytes += size;
                let recycled = aligned < self.virgin_cursor;
                self.virgin_cursor = self.virgin_cursor.max(end);
                return Some((aligned..end, recycled));
            }
        }
        None
    }

    fn free(&mut self, range: Range<u64>) {
        let len = range.end.saturating_sub(range.start);
        self.live_bytes = self.live_bytes.saturating_sub(len);
        let pos = self.free.partition_point(|r| r.start < range.start);
        self.free.insert(pos, range);
        if pos + 1 < self.free.len() && self.free[pos].end == self.free[pos + 1].start {
            self.free[pos].end = self.free[pos + 1].end;
            self.free.remove(pos + 1);
        }
        if pos > 0 && self.free[pos - 1].end == self.free[pos].start {
            self.free[pos - 1].end = self.free[pos].end;
            self.free.remove(pos);
        }
    }
}

pub(crate) struct PlacedAllocation {
    class: HeapClass,
    block_index: usize,
    range: Range<u64>,
    pub(crate) recycled: bool,
    allocator: Arc<Dx12MemoryAllocator>,
}

impl Drop for PlacedAllocation {
    fn drop(&mut self) {
        self.allocator
            .free_placed(self.class, self.block_index, self.range.clone());
    }
}

/// Live memory-allocator diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryStats {
    pub placed_suballoc_enabled: bool,
    pub placed_heaps: usize,
    pub placed_live_bytes: u64,
    pub committed_allocations: u64,
}

struct PlacedPools {
    buffers: Vec<Option<PlacedBlock>>,
    textures: Vec<Option<PlacedBlock>>,
    rtds: Vec<Option<PlacedBlock>>,
}

impl PlacedPools {
    fn pool_mut(&mut self, class: HeapClass) -> &mut Vec<Option<PlacedBlock>> {
        match class {
            HeapClass::Buffers => &mut self.buffers,
            HeapClass::NonRtDsTextures => &mut self.textures,
            HeapClass::RtDsTextures => &mut self.rtds,
        }
    }
}

/// Zero-`gpu-allocator` D3D12 memory manager.
pub struct Dx12MemoryAllocator {
    placed_suballoc_safe: bool,
    pools: Mutex<PlacedPools>,
    committed_count: AtomicU64,
}

impl Dx12MemoryAllocator {
    pub fn new(placed_suballoc_safe: bool) -> Arc<Self> {
        Arc::new(Self {
            placed_suballoc_safe,
            pools: Mutex::new(PlacedPools {
                buffers: Vec::new(),
                textures: Vec::new(),
                rtds: Vec::new(),
            }),
            committed_count: AtomicU64::new(0),
        })
    }

    pub fn placed_suballoc_safe(&self) -> bool {
        self.placed_suballoc_safe
    }

    pub(crate) fn alloc_default_resource(
        self: &Arc<Self>,
        device: &ID3D12Device,
        class: HeapClass,
        desc: &D3D12_RESOURCE_DESC,
        initial_state: D3D12_RESOURCE_STATES,
        clear_value: Option<&D3D12_CLEAR_VALUE>,
        use_placed: bool,
    ) -> Result<(ID3D12Resource, Option<PlacedAllocation>), Dx12Error> {
        if self.placed_suballoc_safe && use_placed {
            // SAFETY: querying static resource size/alignment for a valid `D3D12_RESOURCE_DESC`.
            let info = unsafe { device.GetResourceAllocationInfo(0, &[*desc]) };
            if can_place_in_default_block(info.SizeInBytes, info.Alignment) {
                let align = info.Alignment.max(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64);
                let mut pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
                let vec = pools.pool_mut(class);
                let mut chosen = None;
                for (idx, slot) in vec.iter_mut().enumerate() {
                    if let Some(block) = slot.as_mut() {
                        if let Some((range, recycled)) = block.alloc(info.SizeInBytes, align) {
                            chosen = Some((idx, range, recycled, block.heap.clone()));
                            break;
                        }
                    }
                }
                let (block_index, range, recycled, heap) = if let Some(found) = chosen {
                    found
                } else {
                    let mut fresh = PlacedBlock::new(device, class, DEFAULT_HEAP_BLOCK_SIZE)?;
                    let (range, recycled) = fresh.alloc(info.SizeInBytes, align).ok_or_else(|| {
                        Dx12Error::OutOfMemory("resource exceeds 4 MiB placed block".into())
                    })?;
                    let heap = fresh.heap.clone();
                    let idx = if let Some(empty_idx) = vec.iter().position(Option::is_none) {
                        vec[empty_idx] = Some(fresh);
                        empty_idx
                    } else {
                        vec.push(Some(fresh));
                        vec.len() - 1
                    };
                    (idx, range, recycled, heap)
                };
                drop(pools);

                let mut raw: Option<ID3D12Resource> = None;
                let clear_ptr = clear_value.map(ptr::from_ref);
                // SAFETY: `heap` is a live `DEFAULT` `ID3D12Heap` and `range.start` satisfies
                // `GetResourceAllocationInfo` alignment and bounds.
                let res = unsafe {
                    device.CreatePlacedResource(
                        &heap,
                        range.start,
                        desc,
                        initial_state,
                        clear_ptr,
                        &mut raw,
                    )
                };
                match res {
                    Ok(()) => {
                        let resource = raw.ok_or_else(|| {
                            Dx12Error::OutOfMemory("CreatePlacedResource returned null".into())
                        })?;
                        return Ok((
                            resource,
                            Some(PlacedAllocation {
                                class,
                                block_index,
                                range,
                                recycled,
                                allocator: Arc::clone(self),
                            }),
                        ));
                    }
                    Err(err) => {
                        self.free_placed(class, block_index, range);
                        return Err(Dx12Error::from_win("CreatePlacedResource", &err));
                    }
                }
            }
        }

        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut raw: Option<ID3D12Resource> = None;
        let clear_ptr = clear_value.map(ptr::from_ref);
        // SAFETY: valid committed `DEFAULT` resource descriptor.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                desc,
                initial_state,
                clear_ptr,
                &mut raw,
            )
        }
        .map_err(|e| Dx12Error::from_win("CreateCommittedResource(DEFAULT)", &e))?;
        self.committed_count.fetch_add(1, Ordering::Relaxed);
        let resource = raw
            .ok_or_else(|| Dx12Error::OutOfMemory("CreateCommittedResource returned null".into()))?;
        Ok((resource, None))
    }

    fn free_placed(&self, class: HeapClass, block_index: usize, range: Range<u64>) {
        let mut retired_heap: Option<PlacedBlock> = None;
        {
            let mut pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
            let vec = pools.pool_mut(class);
            let live_blocks = vec.iter().filter(|b| b.is_some()).count();
            if let Some(Some(block)) = vec.get_mut(block_index) {
                block.free(range);
                if block.live_bytes == 0 && live_blocks > 1 {
                    retired_heap = vec[block_index].take();
                }
            }
            while vec.last().is_some_and(Option::is_none) {
                vec.pop();
            }
        }
        drop(retired_heap);
    }
    /// Drops empty 4 MiB placed `DEFAULT` heaps strictly outside `self.pools`.
    pub(crate) fn trim(&self) {
        let (mut out, mut g) = (Vec::new(), self.pools.lock().unwrap_or_else(|e| e.into_inner()));
        { let p = &mut *g; for v in [&mut p.buffers, &mut p.textures, &mut p.rtds] { out.extend(v.iter_mut().filter_map(|s| s.take_if(|b| b.live_bytes == 0))); while v.last().is_some_and(Option::is_none) { v.pop(); } if v.is_empty() { v.shrink_to_fit(); } } }
        drop(g); drop(out);
    }

    pub fn stats(&self) -> MemoryStats {
        let pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
        let mut heaps = 0usize;
        let mut live = 0u64;
        for list in [&pools.buffers, &pools.textures, &pools.rtds] {
            for b in list.iter().flatten() {
                heaps += 1;
                live += b.live_bytes;
            }
        }
        MemoryStats {
            placed_suballoc_enabled: self.placed_suballoc_safe,
            placed_heaps: heaps,
            placed_live_bytes: live,
            committed_allocations: self.committed_count.load(Ordering::Relaxed),
        }
    }
}

/// Resolved D3D12 subresource plane and placed-footprint geometry for a texture copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedTextureCopyPlane {
    pub plane: u32,
    pub footprint_format: DXGI_FORMAT,
    pub bytes_per_block: u32,
    pub block_dim: (u32, u32),
    pub subsampling: (u32, u32),
    pub requires_full_subresource: bool,
}

/// Validates and scales a mip-level extent for `format` and `subsampling`.
///
/// Multi-planar 4:2:0 formats (`NV12`/`P010`) require even underlying mip dimensions regardless
/// of the selected plane (`Plane0`, `Plane1`, or `All`), and `subsampling` must divide the extent
/// evenly instead of silently flooring.
#[inline]
pub(crate) fn subsampled_mip_extent(
    format: types::TextureFormat,
    mut ext: types::Extent3d,
    subsampling: (u32, u32),
    label: &str,
) -> Result<types::Extent3d, Dx12Error> {
    if format.is_multi_planar_format() && ((ext.width | ext.height) & 1) != 0 {
        return Err(Dx12Error::InvalidArgument(format!(
            "{label} multi-planar {format:?} mip extent ({}x{}) must be divisible by 2x2",
            ext.width, ext.height
        )));
    }
    if ext.width % subsampling.0 != 0 || ext.height % subsampling.1 != 0 {
        return Err(Dx12Error::InvalidArgument(format!(
            "{label} subsampled plane mip extent ({}x{}) must be divisible by {}x{}",
            ext.width, ext.height, subsampling.0, subsampling.1
        )));
    }
    ext.width /= subsampling.0;
    ext.height /= subsampling.1;
    Ok(ext)
}

/// Computes `(slice_stride, total_bytes)` for staging a texture upload into an [`UploadRing`].
///
/// Multi-layer 1D/2D array uploads issue one `CopyTextureRegion` per layer, so `slice_stride` is
/// rounded up to `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT` (512 bytes) while single-layer and `D3`
/// uploads keep the packed row-pitched stride `row_pitch * height_blocks`.
pub(crate) fn staged_texture_upload_layout(
    dim: types::TextureDimension,
    row_pitch: u32,
    height_blocks: u32,
    depth_or_array_layers: u32,
) -> Result<(u64, u64), Dx12Error> {
    let packed_slice = u64::from(row_pitch)
        .checked_mul(u64::from(height_blocks))
        .ok_or_else(|| Dx12Error::InvalidArgument("write_texture slice bytes overflow".into()))?;
    let align = u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT);
    let slice_stride = if dim != types::TextureDimension::D3 && depth_or_array_layers > 1 {
        packed_slice
            .checked_add(align - 1)
            .ok_or_else(|| Dx12Error::InvalidArgument("write_texture slice align overflow".into()))?
            & !(align - 1)
    } else {
        packed_slice
    };
    let total_bytes = if depth_or_array_layers == 0 {
        0
    } else {
        slice_stride
            .checked_mul(u64::from(depth_or_array_layers - 1))
            .and_then(|v| v.checked_add(packed_slice))
            .ok_or_else(|| Dx12Error::InvalidArgument("write_texture total bytes overflow".into()))?
    };
    Ok((slice_stride, total_bytes))
}

/// Execution plan for a validated 3D (`TextureDimension::D3`) buffer/texture copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VolumeCopyPlan {
    /// Single `CopyTextureRegion` at `layout.offset` with `Footprint.Height = footprint_height`
    /// and `Footprint.Depth = size.depth_or_array_layers`. When `padded` is `true`, `pSrcBox`
    /// must remain explicit (clamped to `size.height`) so trailing padding rows are not copied.
    Single { footprint_height: u32, padded: bool },
    /// One `CopyTextureRegion` per Z slice at `layout.offset + z * slice_bytes` (512-byte
    /// aligned) with `Footprint.Height = size.height` and `Footprint.Depth = 1`.
    PerSlice,
}

/// Validated placed-footprint pitch, slice stride, and 3D copy plan for a buffer/texture copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferTextureCopyPlan {
    pub row_pitch: u32,
    pub slice_bytes: u64,
    pub volume: VolumeCopyPlan,
}

/// Validates D3D12 pitch/placement alignment, buffer bounds, and 3D `rows_per_image` strategy
/// for a direct buffer/texture copy.
pub(crate) fn plan_buffer_texture_copy(
    dim: types::TextureDimension,
    size: types::Extent3d,
    block_dim: (u32, u32),
    bytes_per_block: u32,
    requires_full_subresource: bool,
    buf_size: u64,
    layout: types::TexelCopyBufferLayout,
) -> Result<BufferTextureCopyPlan, Dx12Error> {
    let d3d12_max_texture3d_dim = crate::dx12::limits::D3D12_MAX_TEXTURE_DIMENSION_3D;
    let (bw, bh) = block_dim;
    let width_blocks = size.width / bw;
    let height_blocks = size.height / bh;
    let dense_row = width_blocks
        .checked_mul(bytes_per_block)
        .ok_or_else(|| Dx12Error::InvalidArgument("texture copy row size overflow".into()))?;
    let row_pitch = layout.bytes_per_row.unwrap_or(dense_row);
    if row_pitch < dense_row {
        return Err(Dx12Error::InvalidArgument("bytes_per_row smaller than dense row".into()));
    }
    if row_pitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT != 0 {
        return Err(Dx12Error::InvalidArgument(
            "D3D12 texture copy bytes_per_row must be a multiple of 256".into(),
        ));
    }
    let placement_align = u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT);
    if layout.offset % placement_align != 0 {
        return Err(Dx12Error::InvalidArgument(
            "D3D12 texture copy buffer offset must be a multiple of 512".into(),
        ));
    }
    let rows_per_image = layout.rows_per_image.unwrap_or(height_blocks);
    if rows_per_image < height_blocks {
        return Err(Dx12Error::InvalidArgument("rows_per_image smaller than height blocks".into()));
    }
    let slice_bytes = u64::from(row_pitch)
        .checked_mul(u64::from(rows_per_image))
        .ok_or_else(|| Dx12Error::InvalidArgument("texture copy slice stride overflow".into()))?;
    let last_slice_bytes = if height_blocks == 0 {
        0
    } else {
        u64::from(row_pitch)
            .checked_mul(u64::from(height_blocks - 1))
            .and_then(|v| v.checked_add(u64::from(dense_row)))
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy tail bytes overflow".into()))?
    };
    let total = if size.depth_or_array_layers == 0 {
        0
    } else {
        slice_bytes
            .checked_mul(u64::from(size.depth_or_array_layers - 1))
            .and_then(|v| v.checked_add(last_slice_bytes))
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy total bytes overflow".into()))?
    };
    let buf_end = layout
        .offset
        .checked_add(total)
        .ok_or_else(|| Dx12Error::InvalidArgument("texture copy buffer end overflow".into()))?;
    if buf_end > buf_size {
        return Err(Dx12Error::InvalidArgument("texture copy exceeds buffer size".into()));
    }
    let is_3d = dim == types::TextureDimension::D3;
    if !is_3d && size.depth_or_array_layers > 1 && slice_bytes % placement_align != 0 {
        return Err(Dx12Error::InvalidArgument(
            "D3D12 multi-layer texture copy slice stride must be a multiple of 512 (D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT)".into(),
        ));
    }
    let volume = if !is_3d
        || size.width == 0
        || size.height == 0
        || size.depth_or_array_layers <= 1
        || rows_per_image == height_blocks
    {
        VolumeCopyPlan::Single { footprint_height: size.height, padded: false }
    } else if requires_full_subresource {
        return Err(Dx12Error::InvalidArgument(
            "D3D12 depth-stencil 3D texture copy does not support padded rows_per_image".into(),
        ));
    } else {
        let padded_height =
            rows_per_image.checked_mul(bh).filter(|&h| h <= d3d12_max_texture3d_dim);
        let full_end = u64::from(size.depth_or_array_layers)
            .checked_mul(u64::from(rows_per_image))
            .and_then(|rows| rows.checked_sub(1))
            .and_then(|rows| rows.checked_mul(u64::from(row_pitch)))
            .and_then(|v| v.checked_add(u64::from(dense_row)))
            .and_then(|v| layout.offset.checked_add(v));
        if let Some(footprint_height) =
            padded_height.filter(|_| full_end.is_some_and(|end| end <= buf_size))
        {
            VolumeCopyPlan::Single { footprint_height, padded: true }
        } else if slice_bytes % placement_align == 0 {
            VolumeCopyPlan::PerSlice
        } else {
            return Err(Dx12Error::InvalidArgument(
                "D3D12 3D texture copy with padded rows_per_image requires a 512-byte-aligned slice stride or buffer space for the full padded footprint (D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT)".into(),
            ));
        }
    };
    Ok(BufferTextureCopyPlan { row_pitch, slice_bytes, volume })
}

impl ResolvedTextureCopyPlane {
    /// Returns the mip-level extent of `tex` scaled by this plane's subsampling factors,
    /// rejecting dimensions that are not evenly divisible.
    #[inline]
    pub(crate) fn mip_extent(
        self,
        tex: &Dx12Texture,
        mip_level: u32,
    ) -> Result<types::Extent3d, Dx12Error> {
        subsampled_mip_extent(
            tex.format,
            tex.size.mip_level_size(mip_level, tex.dimension),
            self.subsampling,
            "texture copy",
        )
    }
}

/// Returns `true` when `(origin, size)` covers the full subresource extent (`mip_ext`) for each
/// `CopyTextureRegion` slice (entire 3D volume for `D3`, full `(width, height)` for `D1`/`D2`).
#[inline]
pub(crate) fn is_full_subresource_slice(
    dim: types::TextureDimension,
    mip_ext: types::Extent3d,
    origin: types::Origin3d,
    size: types::Extent3d,
) -> bool {
    if dim == types::TextureDimension::D3 {
        origin == types::Origin3d::ZERO && size == mip_ext
    } else {
        origin.x == 0 && origin.y == 0 && size.width == mip_ext.width && size.height == mip_ext.height
    }
}

/// Returns `true` when `format` is a typeless DXGI resource `DXGI_FORMAT` (excluding
/// partially typed depth-stencil view-only formats) that cannot be passed directly as a
/// `D3D12_SUBRESOURCE_FOOTPRINT::Format`.
#[inline]
pub(crate) const fn is_typeless_dxgi_format(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R32G32B32A32_TYPELESS
            | DXGI_FORMAT_R32G32B32_TYPELESS
            | DXGI_FORMAT_R16G16B16A16_TYPELESS
            | DXGI_FORMAT_R32G32_TYPELESS
            | DXGI_FORMAT_R32G8X24_TYPELESS
            | DXGI_FORMAT_R10G10B10A2_TYPELESS
            | DXGI_FORMAT_R8G8B8A8_TYPELESS
            | DXGI_FORMAT_R16G16_TYPELESS
            | DXGI_FORMAT_R32_TYPELESS
            | DXGI_FORMAT_R24G8_TYPELESS
            | DXGI_FORMAT_R8G8_TYPELESS
            | DXGI_FORMAT_R16_TYPELESS
            | DXGI_FORMAT_R8_TYPELESS
            | DXGI_FORMAT_BC1_TYPELESS
            | DXGI_FORMAT_BC2_TYPELESS
            | DXGI_FORMAT_BC3_TYPELESS
            | DXGI_FORMAT_BC4_TYPELESS
            | DXGI_FORMAT_BC5_TYPELESS
            | DXGI_FORMAT_B8G8R8A8_TYPELESS
            | DXGI_FORMAT_B8G8R8X8_TYPELESS
            | DXGI_FORMAT_BC6H_TYPELESS
            | DXGI_FORMAT_BC7_TYPELESS
    )
}

/// Resolves the D3D12 plane slice, footprint `DXGI_FORMAT`, block layout, and full-subresource
/// constraint for a buffer/texture copy of `tex_format` and `aspect`.
pub(crate) fn resolve_texture_copy_plane(
    tex_format: types::TextureFormat,
    raw_res_format: DXGI_FORMAT,
    default_plane: u32,
    aspect: types::TextureAspect,
) -> Result<ResolvedTextureCopyPlane, Dx12Error> {
    use types::{TextureAspect as Ta, TextureFormat as Tf};
    let planar = |plane, footprint_format, bytes_per_block, subsampling, requires_full_subresource| {
        Ok(ResolvedTextureCopyPlane {
            plane,
            footprint_format,
            bytes_per_block,
            block_dim: (1, 1),
            subsampling,
            requires_full_subresource,
        })
    };
    match (tex_format, aspect) {
        (Tf::Stencil8, Ta::All | Ta::StencilOnly)
        | (Tf::Depth24PlusStencil8 | Tf::Depth32FloatStencil8, Ta::StencilOnly) => {
            planar(1, DXGI_FORMAT_R8_UINT, 1, (1, 1), true)
        }
        (Tf::Depth16Unorm, Ta::All | Ta::DepthOnly) => {
            planar(0, DXGI_FORMAT_R16_UNORM, 2, (1, 1), true)
        }
        (Tf::Depth32Float, Ta::All | Ta::DepthOnly)
        | (Tf::Depth32FloatStencil8, Ta::DepthOnly) => {
            planar(0, DXGI_FORMAT_R32_FLOAT, 4, (1, 1), true)
        }
        (Tf::NV12, Ta::Plane0) => planar(0, DXGI_FORMAT_R8_UNORM, 1, (1, 1), false),
        (Tf::NV12, Ta::Plane1) => planar(1, DXGI_FORMAT_R8G8_UNORM, 2, (2, 2), false),
        (Tf::P010, Ta::Plane0) => planar(0, DXGI_FORMAT_R16_UNORM, 2, (1, 1), false),
        (Tf::P010, Ta::Plane1) => planar(1, DXGI_FORMAT_R16G16_UNORM, 4, (2, 2), false),
        (
            Tf::Stencil8
            | Tf::Depth16Unorm
            | Tf::Depth24Plus
            | Tf::Depth24PlusStencil8
            | Tf::Depth32Float
            | Tf::Depth32FloatStencil8
            | Tf::NV12
            | Tf::P010,
            _,
        ) => Err(Dx12Error::InvalidArgument(format!(
            "unsupported texture copy format/aspect ({tex_format:?}, {aspect:?})"
        ))),
        (_, Ta::All) => {
            let bytes_per_block = tex_format.block_copy_size(None).ok_or_else(|| {
                Dx12Error::InvalidArgument("unsupported texture copy format".into())
            })?;
            let footprint_format = if raw_res_format.0 != 0
                && !is_typeless_dxgi_format(raw_res_format)
                && !matches!(raw_res_format, DXGI_FORMAT_NV12 | DXGI_FORMAT_P010)
            {
                raw_res_format
            } else {
                map_texture_format(tex_format)
            };
            if footprint_format == DXGI_FORMAT_UNKNOWN {
                return Err(Dx12Error::InvalidArgument("unsupported texture copy format".into()));
            }
            Ok(ResolvedTextureCopyPlane {
                plane: default_plane,
                footprint_format,
                bytes_per_block,
                block_dim: tex_format.block_dimensions(),
                subsampling: (1, 1),
                requires_full_subresource: false,
            })
        }
        _ => Err(Dx12Error::InvalidArgument(format!(
            "invalid aspect {aspect:?} for single-plane texture format {tex_format:?}"
        ))),
    }
}

/// Resolves the D3D12 copy plane and footprint format from `tex`'s live `ID3D12Resource` desc.
pub(crate) fn resolve_dx12_texture_copy(
    tex: &Dx12Texture,
    aspect: types::TextureAspect,
) -> Result<ResolvedTextureCopyPlane, Dx12Error> {
    // SAFETY: `tex.resource` is a live `ID3D12Resource` whose descriptor is immutable.
    let raw_res_format = unsafe { tex.resource.GetDesc() }.Format;
    resolve_texture_copy_plane(tex.format, raw_res_format, tex.plane_slice, aspect)
}

/// Validated staging geometry for [`UploadRing::stage_texture_write`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StagedTextureWritePlan {
    pub plane: u32,
    pub footprint_format: DXGI_FORMAT,
    pub height_blocks: u32,
    pub dense_row: u32,
    pub src_row_stride: u32,
    pub src_rows_per_img: u32,
    pub dst_row_pitch: u32,
    pub slice_bytes: u64,
    pub total_bytes: u64,
}

/// Validates single-sample destination, mip/plane bounds, full-subresource depth-stencil coverage,
/// block alignment, and 256-byte row pitch / 512-byte multi-layer slice sizing for a staged write.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_staged_texture_write(
    format: types::TextureFormat,
    dimension: types::TextureDimension,
    tex_size: types::Extent3d,
    mip_level_count: u32,
    sample_count: u32,
    mip_level: u32,
    origin: types::Origin3d,
    layout: types::TexelCopyBufferLayout,
    size: types::Extent3d,
    resolved: ResolvedTextureCopyPlane,
) -> Result<StagedTextureWritePlan, Dx12Error> {
    if sample_count != 1 {
        return Err(Dx12Error::InvalidArgument(
            "write_texture does not support multisampled textures".into(),
        ));
    }
    if mip_level >= mip_level_count {
        return Err(Dx12Error::InvalidArgument("write_texture mip_level out of range".into()));
    }
    let ((bw, bh), bpb) = (resolved.block_dim, resolved.bytes_per_block);
    let mip_ext = subsampled_mip_extent(
        format, tex_size.mip_level_size(mip_level, dimension), resolved.subsampling, "write_texture",
    )?;
    if resolved.requires_full_subresource
        && !is_full_subresource_slice(dimension, mip_ext, origin, size)
    {
        return Err(Dx12Error::InvalidArgument(
            "write_texture depth-stencil copy must cover the full subresource".into(),
        ));
    }
    let end_x = origin.x.checked_add(size.width)
        .ok_or_else(|| Dx12Error::InvalidArgument("write_texture x + width overflow".into()))?;
    let end_y = origin.y.checked_add(size.height)
        .ok_or_else(|| Dx12Error::InvalidArgument("write_texture y + height overflow".into()))?;
    let end_z = origin.z.checked_add(size.depth_or_array_layers)
        .ok_or_else(|| Dx12Error::InvalidArgument("write_texture z + depth overflow".into()))?;
    if end_x > mip_ext.width || end_y > mip_ext.height || end_z > mip_ext.depth_or_array_layers {
        return Err(Dx12Error::InvalidArgument("write_texture region exceeds mip extent".into()));
    }
    if origin.x % bw != 0 || origin.y % bh != 0 || size.width % bw != 0 || size.height % bh != 0 {
        return Err(Dx12Error::InvalidArgument(
            "write_texture origin/size must align to format block dimensions".into(),
        ));
    }
    let (width_blocks, height_blocks) = (size.width / bw, size.height / bh);
    let dense_row = width_blocks.checked_mul(bpb)
        .ok_or_else(|| Dx12Error::InvalidArgument("write_texture row size overflow".into()))?;
    let src_row_stride = layout.bytes_per_row.unwrap_or(dense_row);
    if src_row_stride < dense_row {
        return Err(Dx12Error::InvalidArgument("bytes_per_row smaller than row size".into()));
    }
    let align_mask = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1;
    let dst_row_pitch = dense_row.checked_add(align_mask)
        .ok_or_else(|| Dx12Error::InvalidArgument("write_texture row pitch overflow".into()))?
        & !align_mask;
    let src_rows_per_img = layout.rows_per_image.unwrap_or(height_blocks);
    if src_rows_per_img < height_blocks {
        return Err(Dx12Error::InvalidArgument("rows_per_image smaller than height blocks".into()));
    }
    let (slice_bytes, total_bytes) = staged_texture_upload_layout(
        dimension, dst_row_pitch, height_blocks, size.depth_or_array_layers,
    )?;
    Ok(StagedTextureWritePlan {
        plane: resolved.plane, footprint_format: resolved.footprint_format,
        height_blocks, dense_row, src_row_stride, src_rows_per_img,
        dst_row_pitch, slice_bytes, total_bytes,
    })
}