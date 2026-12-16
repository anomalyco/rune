//! Zero-`gpu-allocator` DX12 memory manager:
//! - Persistently mapped committed `UPLOAD` / `READBACK` buffers (mapped once at creation)
//! - 4 MiB persistently mapped `UploadRing` slabs pinned by RAII `UploadSlice` leases
//! - Legacy-Intel-safe 4 MiB linear first-fit coalescing placed `DEFAULT` heaps
//!   with committed fallback on legacy Intel UMA

#![allow(unsafe_code)]

mod resource;
mod ring;

pub use resource::{Dx12Buffer, Dx12Sampler, Dx12Texture, Dx12TextureView};
pub(crate) use ring::UploadSlabPin;
pub use ring::{UploadRef, UploadRing, UploadRingStats, UploadSlice};

use std::ops::Range;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::types;
use crate::win_com::d3d12::*;
use crate::win_com::dxgi::*;

use super::{Dx12Error, map_texture_format};

/// 4 MiB block size for placed `DEFAULT` VRAM heaps and persistently mapped upload slabs.
pub const DEFAULT_HEAP_BLOCK_SIZE: u64 = 4 * 1024 * 1024;
pub(crate) const PLACED_MAX_RESOURCE_SIZE: u64 = DEFAULT_HEAP_BLOCK_SIZE / 2;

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
struct PlacedBlock {
    heap: ID3D12Heap,
    free: Vec<Range<u64>>,
    live_bytes: u64,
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
        Ok(Self { heap, free: vec![0..size], live_bytes: 0 })
    }

    fn alloc(&mut self, size: u64, align: u64) -> Option<Range<u64>> {
        let align = align.max(1);
        for i in 0..self.free.len() {
            let r = self.free[i].clone();
            let aligned = (r.start.checked_add(align - 1)?) & !(align - 1);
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
                return Some(aligned..end);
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
    ) -> Result<(ID3D12Resource, Option<PlacedAllocation>), Dx12Error> {
        if self.placed_suballoc_safe {
            // SAFETY: querying static resource size/alignment for a valid `D3D12_RESOURCE_DESC`.
            let info = unsafe { device.GetResourceAllocationInfo(0, &[*desc]) };
            if can_place_in_default_block(info.SizeInBytes, info.Alignment) {
                let align = info.Alignment.max(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64);
                let mut pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
                let vec = pools.pool_mut(class);
                let mut chosen = None;
                for (idx, slot) in vec.iter_mut().enumerate() {
                    if let Some(block) = slot.as_mut() {
                        if let Some(range) = block.alloc(info.SizeInBytes, align) {
                            chosen = Some((idx, range, block.heap.clone()));
                            break;
                        }
                    }
                }
                let (block_index, range, heap) = if let Some(found) = chosen {
                    found
                } else {
                    let mut fresh = PlacedBlock::new(device, class, DEFAULT_HEAP_BLOCK_SIZE)?;
                    let range = fresh.alloc(info.SizeInBytes, align).ok_or_else(|| {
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
                    (idx, range, heap)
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

impl ResolvedTextureCopyPlane {
    /// Returns the mip-level extent of `tex` scaled by this plane's subsampling factors.
    #[inline]
    pub(crate) fn mip_extent(self, tex: &Dx12Texture, mip_level: u32) -> types::Extent3d {
        let mut ext = tex.size.mip_level_size(mip_level, tex.dimension);
        ext.width = (ext.width / self.subsampling.0).max(1);
        ext.height = (ext.height / self.subsampling.1).max(1);
        ext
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

/// Returns `true` when `format` is a typeless (or partially typeless) `DXGI_FORMAT` that cannot be
/// passed directly as a `D3D12_SUBRESOURCE_FOOTPRINT::Format`.
#[inline]
pub(crate) const fn is_typeless_dxgi_format(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R32G8X24_TYPELESS
            | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
            | DXGI_FORMAT_X32_TYPELESS_G8X24_UINT
            | DXGI_FORMAT_R8G8B8A8_TYPELESS
            | DXGI_FORMAT_R32_TYPELESS
            | DXGI_FORMAT_R24G8_TYPELESS
            | DXGI_FORMAT_R24_UNORM_X8_TYPELESS
            | DXGI_FORMAT_X24_TYPELESS_G8_UINT
            | DXGI_FORMAT_R16_TYPELESS
            | DXGI_FORMAT_BC1_TYPELESS
            | DXGI_FORMAT_BC2_TYPELESS
            | DXGI_FORMAT_BC3_TYPELESS
            | DXGI_FORMAT_B8G8R8A8_TYPELESS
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