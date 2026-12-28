//! Concrete DX12 GPU textures, per-subresource state tracking, texture views, and deduplicated
//! samplers.

#![allow(unsafe_code)]

use std::ops::Deref;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rune_alloc::SmallVec;

use crate::win_com::DXGI_SAMPLE_DESC;
use crate::win_com::d3d12::*;

use super::{Dx12MemoryAllocator, HeapClass, PlacedAllocation, can_zero_via_copy};
use crate::dx12::command::{
    build_dsv_desc, build_rtv_desc, build_srv_desc, build_uav_desc, d3d12_plane_count,
    infer_view_dimension, lazy_init_plane_count, srv_plane_slice,
};
use crate::dx12::descriptor_heap::{CpuHandle, DescriptorHeaps, SamplerDescKey};
use crate::dx12::device::{Dx12Counters, Dx12Live};
use crate::dx12::sync::Dx12SyncState;
use crate::dx12::{
    Dx12Error, borrow_interface_temporarily, map_texture_format, map_texture_format_typeless,
    set_debug_name,
};
use crate::error_hub::ErrorHub;
use crate::lazy_init::LazyInit;
use crate::types;

/// Builds per-subresource state storage without allocating for 0 or 1 subresources.
#[inline]
pub(super) fn init_subresource_states(
    initial: D3D12_RESOURCE_STATES,
    count: usize,
) -> SmallVec<D3D12_RESOURCE_STATES, 1> {
    match count {
        0 => SmallVec::new(),
        1 => SmallVec::from_array([initial]),
        _ => SmallVec::from_vec(vec![initial; count]),
    }
}

#[doc(hidden)]
pub struct Dx12TextureInner {
    pub resource: ID3D12Resource,
    pub size: types::Extent3d,
    pub mip_level_count: u32,
    pub array_layer_count: u32,
    pub sample_count: u32,
    pub dimension: types::TextureDimension,
    pub format: types::TextureFormat,
    pub(crate) view_formats: Box<[types::TextureFormat]>,
    pub usage: types::TextureUsages,
    pub plane_slice: u32,
    pub(crate) subresource_states: Mutex<SmallVec<D3D12_RESOURCE_STATES, 1>>,
    pub(crate) lazy_init: Option<Arc<LazyInit>>,
    pub(crate) copy_subrects: Mutex<Vec<[u32; 4]>>,
    pub(crate) device: ID3D12Device,
    pub(crate) heaps: Arc<DescriptorHeaps>,
    pub(crate) sync: Weak<Dx12SyncState>,
    /// Weak so `ErrorHub` callbacks capturing textures, views, or bind groups cannot form a cycle.
    pub(crate) hub: OnceLock<Weak<ErrorHub>>,
    pub(crate) counters: OnceLock<Arc<Dx12Counters>>,
    /// Non-owning link to a swapchain-owned cached default view (populated only via
    /// [`Dx12Texture::init_default_view_cache`]). `Weak` prevents a cycle back through
    /// `Dx12TextureViewInner::texture`, and the leaf mutex serializes upgrades against swapchain
    /// resize refcount checks.
    default_view: Option<Mutex<Weak<Dx12TextureViewInner>>>,
    _placed: Option<PlacedAllocation>,
    _live: Option<Dx12Live>,
}

/// Concrete zero-vtable DX12 GPU texture with per-subresource state tracking.
#[derive(Clone)]
pub struct Dx12Texture {
    pub(crate) inner: Arc<Dx12TextureInner>,
}

impl Deref for Dx12Texture {
    type Target = Dx12TextureInner;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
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
        sync: &Arc<Dx12SyncState>,
        limits: &types::Limits,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
    ) -> Result<Self, Dx12Error> {
        super::validate::validate_texture_desc(desc, limits)?;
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
        let mips = desc.mip_level_count;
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
            SampleDesc: DXGI_SAMPLE_DESC { Count: desc.sample_count, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        let rtds_mask = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0 | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0;
        let class = if flags.0 & rtds_mask != 0 { HeapClass::RtDsTextures } else { HeapClass::NonRtDsTextures };
        let use_placed = class == HeapClass::RtDsTextures
            || can_zero_via_copy(desc.format, dxgi_fmt, desc.dimension, desc.size, mips, desc.sample_count);
        let (resource, placed) = allocator.alloc_default_resource(
            device, class, &rdesc, D3D12_RESOURCE_STATE_COMMON, None, use_placed,
        )?;
        set_debug_name(&resource, desc.label);
        let lazy_init = (class == HeapClass::RtDsTextures || placed.as_ref().is_some_and(|p| p.recycled))
            .then(|| Arc::new(LazyInit::new(mips, array_layers.saturating_mul(lazy_init_plane_count(desc.format)))));
        Ok(Self {
            inner: Arc::new(Dx12TextureInner {
                resource,
                size: desc.size,
                mip_level_count: mips,
                array_layer_count: array_layers,
                sample_count: desc.sample_count,
                dimension: desc.dimension,
                format: desc.format,
                view_formats: desc.view_formats.into(),
                usage: desc.usage,
                plane_slice: 0,
                subresource_states: Mutex::new(init_subresource_states(
                    D3D12_RESOURCE_STATE_COMMON,
                    sub_count,
                )),
                lazy_init,
                copy_subrects: Mutex::new(Vec::new()),
                device: device.clone(),
                heaps: Arc::clone(heaps),
                sync: Arc::downgrade(sync),
                hub: OnceLock::new(),
                counters: OnceLock::new(),
                default_view: None,
                _placed: placed,
                _live: None,
            }),
        })
    }

    #[allow(dead_code)]
    pub(crate) fn from_existing(
        device: ID3D12Device,
        heaps: Arc<DescriptorHeaps>,
        sync: &Arc<Dx12SyncState>,
        resource: ID3D12Resource,
        desc: &types::TextureDescriptor<types::Label<'_>, &[types::TextureFormat]>,
        initial_state: D3D12_RESOURCE_STATES,
    ) -> Self {
        Self::from_existing_plane(device, heaps, sync, resource, desc, initial_state, 0)
    }

    pub(crate) fn from_existing_plane(
        device: ID3D12Device,
        heaps: Arc<DescriptorHeaps>,
        sync: &Arc<Dx12SyncState>,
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
            inner: Arc::new(Dx12TextureInner {
                resource,
                size: desc.size,
                mip_level_count: mips,
                array_layer_count: array_layers,
                sample_count: desc.sample_count.max(1),
                dimension: desc.dimension,
                format: desc.format,
                view_formats: desc.view_formats.into(),
                usage: desc.usage,
                plane_slice,
                subresource_states: Mutex::new(init_subresource_states(initial_state, sub_count)),
                lazy_init: None,
                copy_subrects: Mutex::new(Vec::new()),
                device,
                heaps,
                sync: Arc::downgrade(sync),
                hub: OnceLock::new(),
                counters: OnceLock::new(),
                default_view: None,
                _placed: None,
                _live: None,
            }),
        }
    }

    /// Validates device ownership and `COPY_DST` usage for `write_texture`.
    #[inline]
    pub(crate) fn check_write(&self, expected: &Arc<Dx12SyncState>) -> Result<(), Dx12Error> {
        if !std::ptr::eq(self.sync.as_ptr(), Arc::as_ptr(expected)) {
            return Err(Dx12Error::InvalidArgument(
                "write_texture texture belongs to a different device".into(),
            ));
        }
        if !self.usage.contains(types::TextureUsages::COPY_DST) {
            return Err(Dx12Error::InvalidArgument(
                "write_texture destination lacks COPY_DST".into(),
            ));
        }
        Ok(())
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

    /// Attaches export `hub`/`counters` metadata (and a live counter guard when `track_live` is
    /// `true`). Returns `false` without mutating either `OnceLock` if `expected_heaps` does not
    /// match this texture's owning device heaps (e.g. a concurrent swapchain `configure`).
    pub(crate) fn attach_export(
        &mut self,
        expected_heaps: &Arc<DescriptorHeaps>,
        hub: &Arc<ErrorHub>,
        counters: &Arc<Dx12Counters>,
        track_live: bool,
    ) -> bool {
        if !Arc::ptr_eq(&self.inner.heaps, expected_heaps) {
            return false;
        }
        if track_live {
            let inner =
                Arc::get_mut(&mut self.inner).expect("newly created Dx12Texture is uniquely owned");
            inner.hub = OnceLock::from(Arc::downgrade(hub));
            inner.counters = OnceLock::from(Arc::clone(counters));
            inner._live = Some(Dx12Live::new(&counters.textures));
        } else {
            // Swapchain backbuffers stay shared with `Dx12Surface` (`strong_count >= 2`) and remain
            // bound to one device (switching devices allocates fresh buffers). `expected_heaps` is
            // unique per `Dx12Device` and verified above, so cache `hub`/`counters` once.
            self.inner.hub.get_or_init(|| Arc::downgrade(hub));
            self.inner.counters.get_or_init(|| Arc::clone(counters));
        }
        true
    }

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

    /// Advances `subresource`'s state to `D3D12_RESOURCE_STATE_COPY_DEST`, snapshotting the prior
    /// state slice into `shadow` and returning `Some(prev)` when a barrier is needed before
    /// copying.
    pub(crate) fn take_subresource_copy_dest_transition(
        &self,
        subresource: u32,
        shadow: &mut crate::dx12::command::LazyInitShadow,
    ) -> Option<D3D12_RESOURCE_STATES> {
        let mut states = self.subresource_states.lock().unwrap_or_else(|e| e.into_inner());
        let cur = states.get(subresource as usize).copied()?;
        if cur == D3D12_RESOURCE_STATE_COPY_DEST {
            return None;
        }
        shadow.save_tex_state_snapshot(self, &states);
        states[subresource as usize] = D3D12_RESOURCE_STATE_COPY_DEST;
        Some(cur)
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

    /// Creates and links a cached default view on a newly constructed swapchain backbuffer,
    /// storing only a `Weak` handle inside `Dx12TextureInner` and returning the owning
    /// [`Dx12TextureView`] for the swapchain to hold until resize, unconfigure, or drop.
    pub(crate) fn init_default_view_cache(&mut self) -> Result<Dx12TextureView, Dx12Error> {
        Arc::get_mut(&mut self.inner)
            .expect("newly created swapchain backbuffer is uniquely owned")
            .default_view = Some(Mutex::new(Weak::new()));
        let view = self.create_view_uncached(&types::TextureViewDescriptor::default())?;
        if let Some(slot) = self.inner.default_view.as_ref() {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&view.inner);
        }
        Ok(view)
    }

    /// Returns whether any reference to this backbuffer or its swapchain-owned `cached` default
    /// view exists outside the swapchain's own `(buffers[i], default_views[i])` pair.
    ///
    /// Holds the leaf `default_view` mutex while reading `cached` strong count (`Acquire`) before
    /// `self` strong count (`Acquire`) so a holder cannot transfer its reference between
    /// `cached.texture` and a `Weak::upgrade` across the two reads.
    pub(crate) fn has_external_ref_with_cached_view(&self, cached: &Dx12TextureView) -> bool {
        let guard = self
            .inner
            .default_view
            .as_ref()
            .map(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()));
        let external = Arc::strong_count(&cached.inner) > 1 || Arc::strong_count(&self.inner) > 2;
        drop(guard);
        external
    }

    pub fn create_view(
        &self,
        desc: &types::TextureViewDescriptor<types::Label<'_>>,
    ) -> Result<Dx12TextureView, Dx12Error> {
        if let Some(slot) = self.inner.default_view.as_ref()
            && is_default_view_desc(desc)
        {
            let cached = slot.lock().unwrap_or_else(|e| e.into_inner()).upgrade();
            if let Some(inner) = cached {
                return Ok(Dx12TextureView { inner });
            }
        }
        self.create_view_uncached(desc)
    }

    fn create_view_uncached(
        &self,
        desc: &types::TextureViewDescriptor<types::Label<'_>>,
    ) -> Result<Dx12TextureView, Dx12Error> {
        let (format, effective_usage) = super::validate::validate_texture_view(
            self.format, &self.view_formats, self.usage, self.sample_count, desc,
        )?;
        let (base_mip, base_layer) = (desc.base_mip_level, desc.base_array_layer);
        let (view_dim, mip_count, layer_count) = resolve_texture_view_range(
            self.dimension, self.size, self.mip_level_count, self.array_layer_count, desc,
        )?;
        let is_depth = format.has_depth_aspect() || format.has_stencil_aspect();
        let mut inner = Dx12TextureViewInner {
            texture: self.clone(), format, dimension: view_dim,
            base_mip, mip_count, base_layer, layer_count, aspect: desc.aspect,
            rtv: None, dsv: None, ro_dsvs: Default::default(), srv: None, uav: None,
            heaps: Arc::clone(&self.heaps), _live: OnceLock::new(),
        };
        if !is_depth && effective_usage.contains(types::TextureUsages::RENDER_ATTACHMENT) {
            let h = self.heaps.rtv.alloc(&self.device)?;
            inner.rtv = Some(h);
            let rtv_desc = build_rtv_desc(self, format, view_dim, base_mip, base_layer, layer_count);
            // SAFETY: `self.resource` and `h.raw` are valid for creating an RTV.
            unsafe { self.device.CreateRenderTargetView(&self.resource, Some(&rtv_desc), h.raw) };
        }
        if is_depth && effective_usage.contains(types::TextureUsages::RENDER_ATTACHMENT) {
            let h = self.heaps.dsv.alloc(&self.device)?;
            inner.dsv = Some(h);
            let dsv_desc = build_dsv_desc(
                self, format, view_dim, base_mip, base_layer, layer_count, D3D12_DSV_FLAG_NONE,
            );
            // SAFETY: `self.resource` and `h.raw` are valid for creating a DSV.
            unsafe { self.device.CreateDepthStencilView(&self.resource, Some(&dsv_desc), h.raw) };
        }
        if effective_usage.contains(types::TextureUsages::TEXTURE_BINDING) {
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
        if effective_usage.contains(types::TextureUsages::STORAGE_BINDING)
            && let Some(uav_desc) = build_uav_desc(
                self.sample_count, format, view_dim, base_mip, base_layer, layer_count, self.size.depth_or_array_layers,
            )
        {
            let h = self.heaps.cbv_cpu.alloc(&self.device)?;
            inner.uav = Some(h);
            // SAFETY: `self.resource` and `h.raw` are valid for creating a UAV.
            unsafe { self.device.CreateUnorderedAccessView(&self.resource, None, Some(&uav_desc), h.raw) };
        }
        Ok(Dx12TextureView { inner: Arc::new(inner) })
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
            inner: Arc::new(Dx12TextureViewInner {
                texture: self.clone(),
                format: self.format,
                dimension: view_dim,
                base_mip: mip,
                mip_count: 1,
                base_layer: layer,
                layer_count: 1,
                aspect: types::TextureAspect::All,
                rtv, dsv, ro_dsvs: Default::default(), srv: None, uav: None,
                heaps: Arc::clone(&self.heaps), _live: OnceLock::new(),
            }),
        }))
    }
}

#[inline]
fn is_default_view_desc(desc: &types::TextureViewDescriptor<types::Label<'_>>) -> bool {
    let types::TextureViewDescriptor {
        label,
        format,
        dimension,
        usage,
        aspect,
        base_mip_level,
        mip_level_count,
        base_array_layer,
        array_layer_count,
    } = desc;
    label.is_none()
        && format.is_none()
        && dimension.is_none()
        && usage.is_none()
        && matches!(aspect, types::TextureAspect::All)
        && *base_mip_level == 0
        && mip_level_count.is_none()
        && *base_array_layer == 0
        && array_layer_count.is_none()
}

#[doc(hidden)]
pub struct Dx12TextureViewInner {
    pub texture: Dx12Texture,
    pub format: types::TextureFormat,
    pub dimension: types::TextureViewDimension,
    pub base_mip: u32,
    pub mip_count: u32,
    pub base_layer: u32,
    pub layer_count: u32,
    pub aspect: types::TextureAspect,
    rtv: Option<CpuHandle>,
    dsv: Option<CpuHandle>,
    /// Lazily created read-only DSV variants indexed by `(flags.0 - 1) as usize` (`1..=3`).
    ro_dsvs: [OnceLock<CpuHandle>; 3],
    srv: Option<CpuHandle>,
    uav: Option<CpuHandle>,
    heaps: Arc<DescriptorHeaps>,
    _live: OnceLock<Dx12Live>,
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
    pub(crate) inner: Arc<Dx12TextureViewInner>,
}

impl Deref for Dx12TextureView {
    type Target = Dx12TextureViewInner;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl Dx12TextureView {
    pub(crate) fn attach_live(&mut self, live: Dx12Live) {
        // Cached swapchain default views are shared across frames; keep the first counter guard.
        drop(self.inner._live.set(live));
    }

    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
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
