//! Concrete DX12 GPU resources: persistently mapped committed `UPLOAD`/`READBACK` buffers,
//! placed or committed `DEFAULT` buffers and textures, per-subresource state tracking, views,
//! and deduplicated samplers.

#![allow(unsafe_code)]

use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, OnceLock};

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

use super::{Dx12MemoryAllocator, HeapClass, PlacedAllocation, can_zero_via_copy};
use crate::dx12::command::{
    build_dsv_desc, build_rtv_desc, build_srv_desc, build_uav_desc, d3d12_plane_count,
    infer_view_dimension, lazy_init_plane_count, srv_plane_slice,
};
use crate::dx12::descriptor_heap::{CpuHandle, DescriptorHeaps, SamplerDescKey};
use crate::dx12::readback::{ActiveMapLeases, BufferMapState};
use crate::dx12::sync::Dx12SyncState;
use crate::dx12::{
    Dx12Error, borrow_interface_temporarily, map_texture_format, map_texture_format_typeless,
    set_debug_name,
};
use crate::lazy_init::LazyInit;
use crate::types;

struct Dx12BufferInner {
    resource: ID3D12Resource,
    mapped_ptr: Option<NonNull<u8>>,
    _placed: Option<PlacedAllocation>,
}

// SAFETY: `mapped_ptr` points into `resource`'s persistently mapped host memory; unmapped in `Drop`.
unsafe impl Send for Dx12BufferInner {}
// SAFETY: access to `mapped_ptr` is synchronized via `BufferMapState`, `ActiveMapLeases`, and
// `host_write_lock`.
unsafe impl Sync for Dx12BufferInner {}

impl Drop for Dx12BufferInner {
    fn drop(&mut self) {
        if self.mapped_ptr.is_some() {
            // SAFETY: subresource 0 was persistently mapped once in `Dx12Buffer::new`.
            unsafe { self.resource.Unmap(0, None) };
        }
    }
}

/// Concrete zero-vtable DX12 GPU buffer.
#[derive(Clone)]
pub struct Dx12Buffer {
    pub resource: ID3D12Resource,
    pub gpu_va: u64,
    size: u64,
    pub(crate) aligned_size: u64,
    pub usage: types::BufferUsages,
    pub(crate) heap_type: D3D12_HEAP_TYPE,
    pub(crate) needs_zero_init: Arc<AtomicBool>,
    pub(crate) mapped_ptr: Option<NonNull<u8>>,
    pub(crate) creation_staging: Arc<Mutex<Option<super::UploadSlice>>>,
    pub(crate) last_used_serial: Arc<AtomicU64>,
    pub(crate) state: Arc<Mutex<D3D12_RESOURCE_STATES>>,
    pub(crate) map_state: Arc<Mutex<BufferMapState>>,
    pub(crate) map_leases: Arc<Mutex<ActiveMapLeases>>,
    pub(crate) map_gen: Arc<AtomicU64>,
    pub(crate) pending_map_cb: Arc<Mutex<Option<(u64, Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>)>>>,
    pub(crate) host_write_lock: Arc<Mutex<()>>,
    pub(crate) sync: Arc<Dx12SyncState>,
    inner: Arc<Dx12BufferInner>,
}

// SAFETY: `mapped_ptr` is owned by `inner` and synchronized by `map_state`/`map_leases`/`host_write_lock`.
unsafe impl Send for Dx12Buffer {}
// SAFETY: all mutable state inside `Dx12Buffer` is synchronized via `Mutex` / atomics.
unsafe impl Sync for Dx12Buffer {}

impl Dx12Buffer {
    pub(crate) fn new(
        device: &ID3D12Device,
        allocator: &Arc<Dx12MemoryAllocator>,
        sync: &Arc<Dx12SyncState>,
        desc: &types::BufferDescriptor<types::Label<'_>>,
    ) -> Result<Self, Dx12Error> {
        let aligned_size = if desc.usage.contains(types::BufferUsages::UNIFORM) {
            (desc.size.max(4).saturating_add(255)) & !255
        } else {
            desc.size.max(4)
        };
        let is_readback = desc.usage.contains(types::BufferUsages::MAP_READ);
        let is_upload = !is_readback && desc.usage.contains(types::BufferUsages::MAP_WRITE);
        let (heap_type, initial_state) = if is_readback {
            (D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)
        } else if is_upload {
            (D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)
        } else {
            (D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON)
        };
        let mut flags = D3D12_RESOURCE_FLAG_NONE;
        if desc.usage.contains(types::BufferUsages::STORAGE) && heap_type == D3D12_HEAP_TYPE_DEFAULT
        {
            flags |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        }
        let rdesc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: aligned_size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
        };
        let (resource, placed) = if heap_type == D3D12_HEAP_TYPE_DEFAULT {
            allocator.alloc_default_resource(device, HeapClass::Buffers, &rdesc, initial_state, None, true)?
        } else {
            let hp = D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() };
            let mut raw: Option<ID3D12Resource> = None;
            // SAFETY: valid committed host-visible buffer descriptor.
            unsafe {
                device.CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rdesc, initial_state, None, &mut raw)
            }
            .map_err(|e| Dx12Error::from_win("CreateCommittedResource(host buffer)", &e))?;
            (raw.ok_or_else(|| Dx12Error::OutOfMemory("null host buffer".into()))?, None)
        };
        set_debug_name(&resource, desc.label);

        let mapped_ptr = if heap_type != D3D12_HEAP_TYPE_DEFAULT {
            let mut ptr_raw = ptr::null_mut();
            let read_range = if heap_type == D3D12_HEAP_TYPE_UPLOAD {
                Some(D3D12_RANGE { Begin: 0, End: 0 })
            } else {
                None
            };
            // SAFETY: committed `UPLOAD`/`READBACK` buffer supports persistent CPU mapping.
            unsafe { resource.Map(0, read_range.as_ref().map(ptr::from_ref), Some(&mut ptr_raw)) }
                .map_err(|e| Dx12Error::from_win("Map(persistent buffer)", &e))?;
            NonNull::new(ptr_raw.cast::<u8>())
        } else {
            None
        };
        // SAFETY: live D3D12 buffer has a constant GPU virtual address for its lifetime.
        let gpu_va = unsafe { resource.GetGPUVirtualAddress() };
        let is_recycled = placed.as_ref().is_some_and(|p| p.recycled);
        let staging_size = if is_recycled { aligned_size } else { desc.size.max(4) };
        let creation_staging = if desc.mapped_at_creation && heap_type == D3D12_HEAP_TYPE_DEFAULT {
            let mut slice = sync.upload_ring.alloc_upload_slice(device, staging_size, 4)?;
            slice.as_mut_slice().fill(0);
            Some(slice)
        } else {
            None
        };
        let initial_map_state = if desc.mapped_at_creation
            && (mapped_ptr.is_some() || creation_staging.is_some())
        {
            BufferMapState::Mapped { mode: types::MapMode::Write, range: 0..desc.size }
        } else {
            BufferMapState::Unmapped
        };
        let inner = Arc::new(Dx12BufferInner {
            resource: resource.clone(),
            mapped_ptr,
            _placed: placed,
        });
        Ok(Self {
            resource,
            gpu_va,
            size: desc.size,
            aligned_size,
            usage: desc.usage,
            heap_type,
            needs_zero_init: Arc::new(AtomicBool::new(
                heap_type == D3D12_HEAP_TYPE_DEFAULT && !desc.mapped_at_creation && is_recycled,
            )),
            mapped_ptr,
            creation_staging: Arc::new(Mutex::new(creation_staging)),
            last_used_serial: Arc::new(AtomicU64::new(0)),
            state: Arc::new(Mutex::new(initial_state)),
            map_state: Arc::new(Mutex::new(initial_map_state)),
            map_leases: Arc::new(Mutex::new(ActiveMapLeases::default())),
            map_gen: Arc::new(AtomicU64::new(0)),
            pending_map_cb: Arc::new(Mutex::new(None)),
            host_write_lock: Arc::new(Mutex::new(())),
            sync: Arc::clone(sync),
            inner,
        })
    }

    #[inline]
    pub fn size(&self) -> u64 {
        self.size
    }

    #[inline]
    pub fn usage(&self) -> types::BufferUsages {
        self.usage
    }

    pub fn destroy(&self) {
        self.destroy_buffer();
    }

    /// Returns the currently committed D3D12 resource state of this buffer (updated on `submit`).
    pub fn committed_state(&self) -> D3D12_RESOURCE_STATES {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[inline]
    pub(crate) fn identity(&self) -> usize {
        Arc::as_ptr(&self.inner).addr()
    }

    pub(crate) fn transition_on(
        &self,
        list: &ID3D12GraphicsCommandList,
        target: D3D12_RESOURCE_STATES,
    ) {
        if self.heap_type != D3D12_HEAP_TYPE_DEFAULT {
            return;
        }
        let mut cur = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *cur == target {
            if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                let barrier = D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                            // SAFETY: `self.resource` outlives this synchronous `ResourceBarrier` call.
                            pResource: unsafe { borrow_interface_temporarily(&self.resource) },
                        }),
                    },
                };
                // SAFETY: valid UAV barrier on open command list.
                unsafe { list.ResourceBarrier(&[barrier]) };
            }
            return;
        }
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: `self.resource` outlives this synchronous `ResourceBarrier` call.
                    pResource: unsafe { borrow_interface_temporarily(&self.resource) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: *cur,
                    StateAfter: target,
                }),
            },
        };
        // SAFETY: valid state transition barrier on open command list.
        unsafe { list.ResourceBarrier(&[barrier]) };
        *cur = target;
    }
}

pub(crate) struct Dx12TextureInner {
    _placed: Option<PlacedAllocation>,
}

/// Concrete zero-vtable DX12 GPU texture with per-subresource state tracking.
#[derive(Clone)]
pub struct Dx12Texture {
    pub resource: ID3D12Resource,
    pub size: types::Extent3d,
    pub mip_level_count: u32,
    pub array_layer_count: u32,
    pub sample_count: u32,
    pub dimension: types::TextureDimension,
    pub format: types::TextureFormat,
    pub usage: types::TextureUsages,
    pub plane_slice: u32,
    pub(crate) subresource_states: Arc<Mutex<Vec<D3D12_RESOURCE_STATES>>>,
    pub(crate) lazy_init: Option<Arc<LazyInit>>,
    pub(crate) copy_subrects: Arc<Mutex<Vec<[u32; 4]>>>,
    pub(crate) device: ID3D12Device,
    pub(crate) heaps: Arc<DescriptorHeaps>,
    pub(crate) inner: Arc<Dx12TextureInner>,
}

/// Validates and resolves `(view_dim, mip_count, layer_count)` for `desc` against texture bounds,
/// defaulting `D1`/`D2`/`D3` to `1`, `Cube` to `6`, and `D2Array`/`CubeArray` to remaining layers
/// (matching WebGPU, Vulkan, and Metal), and requiring square `D2` faces for cube views.
pub(crate) fn resolve_texture_view_range(
    tex_dim: types::TextureDimension,
    tex_size: types::Extent3d,
    tex_mips: u32,
    tex_layers: u32,
    desc: &types::TextureViewDescriptor<types::Label<'_>>,
) -> Result<(types::TextureViewDimension, u32, u32), Dx12Error> {
    use crate::types::TextureViewDimension as Tvd;
    let check = |base: u32, count: Option<u32>, def: u32, total: u32, name: &str| {
        let rem = total.checked_sub(base).filter(|&r| r > 0)
            .ok_or_else(|| Dx12Error::InvalidArgument(format!("texture view base_{name} out of range")))?;
        let len = count.unwrap_or(def);
        (len > 0 && len <= rem).then_some(len)
            .ok_or_else(|| Dx12Error::InvalidArgument(format!("texture view {name}_count out of range")))
    };
    let (base_mip, base_layer) = (desc.base_mip_level, desc.base_array_layer);
    let mip_count = check(base_mip, desc.mip_level_count, tex_mips.saturating_sub(base_mip), tex_mips, "mip_level")?;
    let view_dim = desc.dimension.unwrap_or_else(|| {
        infer_view_dimension(tex_dim, tex_layers, base_layer, desc.array_layer_count.unwrap_or(1))
    });
    if view_dim.compatible_texture_dimension() != tex_dim {
        return Err(Dx12Error::InvalidArgument(format!("texture view dimension {view_dim:?} incompatible with {tex_dim:?}")));
    }
    let layer_count = if matches!(tex_dim, types::TextureDimension::D1 | types::TextureDimension::D3) {
        let len = desc.array_layer_count.unwrap_or(1);
        (base_layer == 0 && len == 1).then_some(len)
            .ok_or_else(|| Dx12Error::InvalidArgument(format!("{tex_dim:?} texture view requires base_array_layer == 0 and array_layer_count == 1")))?
    } else {
        let def = match view_dim {
            Tvd::D1 | Tvd::D2 | Tvd::D3 => 1,
            Tvd::Cube => 6,
            Tvd::D2Array | Tvd::CubeArray => tex_layers.saturating_sub(base_layer),
        };
        check(base_layer, desc.array_layer_count, def, tex_layers, "array_layer")?
    };
    if matches!(view_dim, Tvd::D1 | Tvd::D2) && layer_count != 1 {
        return Err(Dx12Error::InvalidArgument(format!("texture view dimension {view_dim:?} requires array_layer_count == 1")));
    }
    let is_cube_tex = tex_dim == types::TextureDimension::D2 && tex_size.width == tex_size.height;
    if (view_dim == Tvd::Cube && (!is_cube_tex || layer_count != 6))
        || (view_dim == Tvd::CubeArray && (!is_cube_tex || layer_count == 0 || layer_count % 6 != 0))
    {
        return Err(Dx12Error::InvalidArgument("cube texture view requires square D2 texture and valid 6-layer count".into()));
    }
    Ok((view_dim, mip_count, layer_count))
}

impl Dx12Texture {
    pub(crate) fn new(
        device: &ID3D12Device,
        allocator: &Arc<Dx12MemoryAllocator>,
        heaps: &Arc<DescriptorHeaps>,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
    ) -> Result<Self, Dx12Error> {
        if desc.size.width == 0 || desc.size.height == 0 || desc.size.depth_or_array_layers == 0 {
            return Err(Dx12Error::InvalidArgument("texture dimensions must be non-zero".into()));
        }
        let is_depth = desc.format.has_depth_aspect() || desc.format.has_stencil_aspect();
        let needs_typeless = !desc.view_formats.is_empty()
            || (is_depth && desc.usage.contains(types::TextureUsages::TEXTURE_BINDING));
        let dxgi_fmt = if needs_typeless {
            map_texture_format_typeless(desc.format)
        } else {
            map_texture_format(desc.format)
        };
        let mut flags = D3D12_RESOURCE_FLAG_NONE;
        if desc.usage.contains(types::TextureUsages::RENDER_ATTACHMENT) {
            if is_depth {
                flags |= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
                if !desc.usage.contains(types::TextureUsages::TEXTURE_BINDING) {
                    flags |= D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
                }
            } else {
                flags |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
            }
        }
        if desc.usage.contains(types::TextureUsages::STORAGE_BINDING) {
            flags |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        }
        let dim = match desc.dimension {
            types::TextureDimension::D1 => D3D12_RESOURCE_DIMENSION_TEXTURE1D,
            types::TextureDimension::D2 => D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            types::TextureDimension::D3 => D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        };
        let mips = desc.mip_level_count.max(1);
        let depth_or_layers = u16::try_from(desc.size.depth_or_array_layers)
            .map_err(|_| Dx12Error::InvalidArgument("texture depth_or_array_layers exceeds u16::MAX".into()))?;
        let mips_u16 = u16::try_from(mips)
            .map_err(|_| Dx12Error::InvalidArgument("texture mip_level_count exceeds u16::MAX".into()))?;
        let array_layers = if desc.dimension == types::TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers };
        let sub_count = (mips as usize)
            .checked_mul(array_layers as usize)
            .and_then(|n| n.checked_mul(d3d12_plane_count(desc.format) as usize))
            .ok_or_else(|| Dx12Error::InvalidArgument("texture subresource count overflow".into()))?;
        let rdesc = D3D12_RESOURCE_DESC {
            Dimension: dim,
            Alignment: 0,
            Width: u64::from(desc.size.width),
            Height: desc.size.height,
            DepthOrArraySize: depth_or_layers,
            MipLevels: mips_u16,
            Format: dxgi_fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: desc.sample_count.max(1), Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        let rtds_mask = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0;
        let class = if flags.0 & rtds_mask != 0 { HeapClass::RtDsTextures } else { HeapClass::NonRtDsTextures };
        let use_placed = class == HeapClass::RtDsTextures
            || can_zero_via_copy(desc.format, dxgi_fmt, desc.dimension, desc.size, mips, desc.sample_count.max(1));
        let (resource, placed) = allocator.alloc_default_resource(
            device, class, &rdesc, D3D12_RESOURCE_STATE_COMMON, None, use_placed,
        )?;
        set_debug_name(&resource, desc.label);
        let lazy_init = (class == HeapClass::RtDsTextures || placed.as_ref().is_some_and(|p| p.recycled))
            .then(|| Arc::new(LazyInit::new(mips, array_layers.saturating_mul(lazy_init_plane_count(desc.format)))));
        Ok(Self {
            resource,
            size: desc.size,
            mip_level_count: mips,
            array_layer_count: array_layers,
            sample_count: desc.sample_count.max(1),
            dimension: desc.dimension,
            format: desc.format,
            usage: desc.usage,
            plane_slice: 0,
            subresource_states: Arc::new(Mutex::new(vec![D3D12_RESOURCE_STATE_COMMON; sub_count])),
            lazy_init,
            copy_subrects: Arc::new(Mutex::new(Vec::new())),
            device: device.clone(),
            heaps: Arc::clone(heaps),
            inner: Arc::new(Dx12TextureInner { _placed: placed }),
        })
    }

    #[allow(dead_code)]
    pub(crate) fn from_existing(
        device: ID3D12Device,
        heaps: Arc<DescriptorHeaps>,
        resource: ID3D12Resource,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
        initial_state: D3D12_RESOURCE_STATES,
    ) -> Self {
        Self::from_existing_plane(device, heaps, resource, desc, initial_state, 0)
    }

    pub(crate) fn from_existing_plane(
        device: ID3D12Device,
        heaps: Arc<DescriptorHeaps>,
        resource: ID3D12Resource,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
        initial_state: D3D12_RESOURCE_STATES,
        plane_slice: u32,
    ) -> Self {
        let mips = desc.mip_level_count.max(1);
        let array_layers = if desc.dimension == types::TextureDimension::D3 {
            1
        } else {
            desc.size.depth_or_array_layers.max(1)
        };
        let planes = (plane_slice as usize).saturating_add(1).max(d3d12_plane_count(desc.format) as usize);
        let sub_count = (mips as usize) * (array_layers as usize) * planes;
        Self {
            resource,
            size: desc.size,
            mip_level_count: mips,
            array_layer_count: array_layers,
            sample_count: desc.sample_count.max(1),
            dimension: desc.dimension,
            format: desc.format,
            usage: desc.usage,
            plane_slice,
            subresource_states: Arc::new(Mutex::new(vec![initial_state; sub_count])),
            lazy_init: None,
            copy_subrects: Arc::new(Mutex::new(Vec::new())),
            device,
            heaps,
            inner: Arc::new(Dx12TextureInner { _placed: None }),
        }
    }

    #[inline] #[must_use] pub fn size(&self) -> types::Extent3d { self.size }
    #[inline] #[must_use] pub fn width(&self) -> u32 { self.size.width }
    #[inline] #[must_use] pub fn height(&self) -> u32 { self.size.height }
    #[inline] #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.size.depth_or_array_layers }
    #[inline] #[must_use] pub fn mip_level_count(&self) -> u32 { self.mip_level_count }
    #[inline] #[must_use] pub fn sample_count(&self) -> u32 { self.sample_count }
    #[inline] #[must_use] pub fn dimension(&self) -> types::TextureDimension { self.dimension }
    #[inline] #[must_use] pub fn format(&self) -> types::TextureFormat { self.format }
    #[inline] #[must_use] pub fn usage(&self) -> types::TextureUsages { self.usage }

    #[must_use]
    pub fn as_image_copy(&self) -> types::TexelCopyTextureInfo<&Self> {
        types::TexelCopyTextureInfo {
            texture: self,
            mip_level: 0,
            origin: types::Origin3d::ZERO,
            aspect: types::TextureAspect::All,
        }
    }

    pub fn destroy(&self) {}

    #[inline]
    pub(crate) fn identity(&self) -> usize {
        Arc::as_ptr(&self.inner).addr()
    }

    #[inline] pub(crate) fn plane_count(&self) -> u32 { self.plane_slice.saturating_add(1).max(d3d12_plane_count(self.format)) }
    #[inline] pub(crate) fn subresource_count(&self) -> usize { (self.mip_level_count as usize) * (self.array_layer_count as usize) * (self.plane_count() as usize) }

    pub fn set_next_copy_subrects(&self, rects: &[[u32; 4]]) {
        let mut guard = self.copy_subrects.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        guard.extend_from_slice(rects);
    }

    pub(crate) fn take_copy_subrects(&self) -> Vec<[u32; 4]> {
        let mut guard = self.copy_subrects.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }

    #[inline] pub fn calc_subresource(&self, mip_level: u32, array_layer: u32) -> u32 { self.calc_subresource_plane(mip_level, array_layer, self.plane_slice) }
    #[inline]
    pub(crate) fn calc_subresource_plane(&self, mip_level: u32, array_layer: u32, plane: u32) -> u32 {
        mip_level + array_layer * self.mip_level_count + plane * self.mip_level_count * self.array_layer_count
    }

    /// Returns the currently committed D3D12 resource state of `subresource` (updated on `submit`).
    pub fn committed_subresource_state(&self, subresource: u32) -> D3D12_RESOURCE_STATES {
        let guard = self.subresource_states.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(subresource as usize)
            .copied()
            .unwrap_or(D3D12_RESOURCE_STATE_COMMON)
    }

    pub(crate) fn transition_subresource_on(
        &self,
        list: &ID3D12GraphicsCommandList,
        subresource: u32,
        target: D3D12_RESOURCE_STATES,
    ) {
        let mut states = self.subresource_states.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cur) = states.get_mut(subresource as usize) else {
            return;
        };
        if *cur == target {
            if target == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                let barrier = D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                            // SAFETY: `self.resource` outlives this synchronous `ResourceBarrier` call.
                            pResource: unsafe { borrow_interface_temporarily(&self.resource) },
                        }),
                    },
                };
                // SAFETY: valid UAV barrier on open command list.
                unsafe { list.ResourceBarrier(&[barrier]) };
            }
            return;
        }
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: `self.resource` outlives this synchronous `ResourceBarrier` call.
                    pResource: unsafe { borrow_interface_temporarily(&self.resource) },
                    Subresource: subresource,
                    StateBefore: *cur,
                    StateAfter: target,
                }),
            },
        };
        // SAFETY: valid per-subresource transition barrier on open command list.
        unsafe { list.ResourceBarrier(&[barrier]) };
        *cur = target;
    }

    pub fn create_view(
        &self,
        desc: &types::TextureViewDescriptor<types::Label<'_>>,
    ) -> Result<Dx12TextureView, Dx12Error> {
        let (format, base_mip, base_layer) = (desc.format.unwrap_or(self.format), desc.base_mip_level, desc.base_array_layer);
        let (view_dim, mip_count, layer_count) = resolve_texture_view_range(
            self.dimension, self.size, self.mip_level_count, self.array_layer_count, desc,
        )?;
        let is_depth = format.has_depth_aspect() || format.has_stencil_aspect();
        let mut inner = Dx12TextureViewInner {
            rtv: None, dsv: None, ro_dsvs: Default::default(), srv: None, uav: None, heaps: Arc::clone(&self.heaps),
        };
        if !is_depth && self.usage.contains(types::TextureUsages::RENDER_ATTACHMENT) {
            let h = self.heaps.rtv.alloc(&self.device)?;
            inner.rtv = Some(h);
            let rtv_desc = build_rtv_desc(self, format, view_dim, base_mip, base_layer, layer_count);
            // SAFETY: `self.resource` and `h.raw` are valid for creating an RTV.
            unsafe { self.device.CreateRenderTargetView(&self.resource, Some(&rtv_desc), h.raw) };
        }
        if is_depth && self.usage.contains(types::TextureUsages::RENDER_ATTACHMENT) {
            let h = self.heaps.dsv.alloc(&self.device)?;
            inner.dsv = Some(h);
            let dsv_desc = build_dsv_desc(
                self, format, view_dim, base_mip, base_layer, layer_count, D3D12_DSV_FLAG_NONE,
            );
            // SAFETY: `self.resource` and `h.raw` are valid for creating a DSV.
            unsafe { self.device.CreateDepthStencilView(&self.resource, Some(&dsv_desc), h.raw) };
        }
        if self.usage.contains(types::TextureUsages::TEXTURE_BINDING) {
            let h = self.heaps.cbv_cpu.alloc(&self.device)?;
            inner.srv = Some(h);
            let srv_plane =
                srv_plane_slice(self.format, format, desc.aspect, self.plane_slice, self.plane_count());
            let srv_desc = build_srv_desc(
                self.sample_count, format, desc.aspect, view_dim,
                base_mip, mip_count, base_layer, layer_count, srv_plane,
            );
            // SAFETY: `self.resource` and `h.raw` are valid for creating an SRV.
            unsafe { self.device.CreateShaderResourceView(&self.resource, Some(&srv_desc), h.raw) };
        }
        if self.usage.contains(types::TextureUsages::STORAGE_BINDING)
            && let Some(uav_desc) = build_uav_desc(
                self.sample_count, format, view_dim, base_mip, base_layer, layer_count, self.size.depth_or_array_layers,
            )
        {
            let h = self.heaps.cbv_cpu.alloc(&self.device)?;
            inner.uav = Some(h);
            // SAFETY: `self.resource` and `h.raw` are valid for creating a UAV.
            unsafe { self.device.CreateUnorderedAccessView(&self.resource, None, Some(&uav_desc), h.raw) };
        }
        Ok(Dx12TextureView {
            texture: self.clone(), format, dimension: view_dim,
            base_mip, mip_count, base_layer, layer_count, aspect: desc.aspect,
            inner: Arc::new(inner),
        })
    }

    /// Allocates a single RTV- or DSV-only view for clearing `(mip, layer)` without consuming SRV/UAV slots.
    pub(crate) fn create_clear_view(&self, mip: u32, layer: u32) -> Result<Option<Dx12TextureView>, Dx12Error> {
        if !self.usage.contains(types::TextureUsages::RENDER_ATTACHMENT) {
            return Ok(None);
        }
        let is_depth = self.format.has_depth_aspect() || self.format.has_stencil_aspect();
        if is_depth && self.dimension == types::TextureDimension::D3 {
            return Ok(None);
        }
        let view_dim = if self.dimension == types::TextureDimension::D3 {
            types::TextureViewDimension::D3
        } else if self.array_layer_count > 1 || layer > 0 {
            types::TextureViewDimension::D2Array
        } else {
            types::TextureViewDimension::D2
        };
        let (rtv, dsv) = if is_depth {
            let h = self.heaps.dsv.alloc(&self.device)?;
            let d = build_dsv_desc(self, self.format, view_dim, mip, layer, 1, D3D12_DSV_FLAG_NONE);
            // SAFETY: `self.resource` and `h.raw` are valid for creating a DSV.
            unsafe { self.device.CreateDepthStencilView(&self.resource, Some(&d), h.raw) };
            (None, Some(h))
        } else {
            let h = self.heaps.rtv.alloc(&self.device)?;
            let d = build_rtv_desc(self, self.format, view_dim, mip, layer, 1);
            // SAFETY: `self.resource` and `h.raw` are valid for creating an RTV.
            unsafe { self.device.CreateRenderTargetView(&self.resource, Some(&d), h.raw) };
            (Some(h), None)
        };
        Ok(Some(Dx12TextureView {
            texture: self.clone(),
            format: self.format,
            dimension: view_dim,
            base_mip: mip,
            mip_count: 1,
            base_layer: layer,
            layer_count: 1,
            aspect: types::TextureAspect::All,
            inner: Arc::new(Dx12TextureViewInner {
                rtv, dsv, ro_dsvs: Default::default(), srv: None, uav: None, heaps: Arc::clone(&self.heaps),
            }),
        }))
    }
}

struct Dx12TextureViewInner {
    rtv: Option<CpuHandle>,
    dsv: Option<CpuHandle>,
    /// Lazily created read-only DSV variants indexed by `(flags.0 - 1) as usize` (`1..=3`).
    ro_dsvs: [OnceLock<CpuHandle>; 3],
    srv: Option<CpuHandle>,
    uav: Option<CpuHandle>,
    heaps: Arc<DescriptorHeaps>,
}

impl Drop for Dx12TextureViewInner {
    fn drop(&mut self) {
        // SAFETY: each handle is uniquely owned by this `Dx12TextureViewInner`, freed once on drop,
        // and any in-flight command buffers retain a clone of `Dx12TextureView` until completion.
        unsafe {
            if let Some(h) = self.rtv { self.heaps.rtv.free(h); }
            if let Some(h) = self.dsv { self.heaps.dsv.free(h); }
            for slot in &mut self.ro_dsvs {
                if let Some(h) = slot.take() { self.heaps.dsv.free(h); }
            }
            if let Some(h) = self.srv { self.heaps.cbv_cpu.free(h); }
            if let Some(h) = self.uav { self.heaps.cbv_cpu.free(h); }
        }
    }
}

/// Concrete zero-vtable DX12 texture view.
#[derive(Clone)]
pub struct Dx12TextureView {
    pub texture: Dx12Texture,
    pub format: types::TextureFormat,
    pub dimension: types::TextureViewDimension,
    pub base_mip: u32,
    pub mip_count: u32,
    pub base_layer: u32,
    pub layer_count: u32,
    pub aspect: types::TextureAspect,
    inner: Arc<Dx12TextureViewInner>,
}

impl Dx12TextureView {
    #[inline]
    pub(crate) fn rtv(&self) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        self.inner.rtv.map(|h| h.raw)
    }
    #[inline]
    pub(crate) fn dsv(&self) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        self.inner.dsv.map(|h| h.raw)
    }
    /// Returns the CPU DSV handle matching `flags` (`0..=3`), lazily creating and caching read-only
    /// variants (`READ_ONLY_DEPTH`, `READ_ONLY_STENCIL`, or both) without poisoning on alloc failure.
    pub(crate) fn dsv_with_flags(
        &self,
        flags: D3D12_DSV_FLAGS,
    ) -> Result<Option<D3D12_CPU_DESCRIPTOR_HANDLE>, Dx12Error> {
        if flags == D3D12_DSV_FLAG_NONE {
            return Ok(self.dsv());
        }
        if !(1..=3).contains(&flags.0) {
            return Err(Dx12Error::InvalidArgument(format!("invalid DSV flags: {}", flags.0)));
        }
        if self.inner.dsv.is_none() {
            return Ok(None);
        }
        let slot = &self.inner.ro_dsvs[(flags.0 - 1) as usize];
        if let Some(h) = slot.get() {
            return Ok(Some(h.raw));
        }
        let h = self.inner.heaps.dsv.alloc(&self.texture.device)?;
        let dsv_desc = build_dsv_desc(
            &self.texture, self.format, self.dimension,
            self.base_mip, self.base_layer, self.layer_count, flags,
        );
        // SAFETY: `self.texture.resource` and `h.raw` are valid; `self.inner.dsv.is_some()` confirms
        // depth/stencil `RENDER_ATTACHMENT` compatibility, and `flags` is in `1..=3`.
        unsafe { self.texture.device.CreateDepthStencilView(&self.texture.resource, Some(&dsv_desc), h.raw) };
        match slot.set(h) {
            Ok(()) => Ok(Some(h.raw)),
            Err(dup) => {
                // SAFETY: `dup` lost the `OnceLock::set` race and was never returned or submitted.
                unsafe { self.inner.heaps.dsv.free(dup) };
                Ok(slot.get().map(|existing| existing.raw))
            }
        }
    }
    #[inline]
    pub(crate) fn srv(&self) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        self.inner.srv.map(|h| h.raw)
    }
    #[inline]
    pub(crate) fn uav(&self) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        self.inner.uav.map(|h| h.raw)
    }
}

struct Dx12SamplerInner {
    key: SamplerDescKey,
    heaps: Arc<DescriptorHeaps>,
}

impl Drop for Dx12SamplerInner {
    fn drop(&mut self) {
        self.heaps.samplers.release_sampler(self.key);
    }
}

/// Concrete zero-vtable DX12 deduplicated sampler handle pointing into the 2048-slot sampler heap.
#[derive(Clone)]
pub struct Dx12Sampler {
    pub heap_index: u32,
    _inner: Arc<Dx12SamplerInner>,
}

impl Dx12Sampler {
    pub(crate) fn new(
        device: &ID3D12Device,
        heaps: &Arc<DescriptorHeaps>,
        desc: &types::SamplerDescriptor<types::Label<'_>>,
    ) -> Result<Self, Dx12Error> {
        let d3d = DescriptorHeaps::build_sampler_desc(desc);
        let (heap_index, key) = heaps.samplers.create_sampler(device, &d3d)?;
        Ok(Self {
            heap_index,
            _inner: Arc::new(Dx12SamplerInner { key, heaps: Arc::clone(heaps) }),
        })
    }
}