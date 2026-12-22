//! Concrete `Dx12BindGroupLayout` and `Dx12BindGroup` creation with binding arrays,
//! declaration-order dynamic buffers, and RAII temporary descriptor guards.

#![allow(unsafe_code)]

use std::num::NonZeroU32;
use std::ops::Deref;
use std::sync::Arc;

use rune_alloc::{SmallBuf, SmallVec};

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN};

use crate::dx12::descriptor_heap::{CpuHandle, DescriptorHeaps, DualHandle, SamplerIndexBuffer};
use crate::dx12::upload::{Dx12Buffer, Dx12Sampler, Dx12TextureView};
use crate::dx12::Dx12Error;
use crate::types;

/// Concrete bind group layout storing entries in caller-declared order.
#[derive(Clone, Debug)]
pub struct Dx12BindGroupLayout {
    pub label: Option<Arc<str>>,
    pub entries: Arc<[types::BindGroupLayoutEntry]>,
}

impl Dx12BindGroupLayout {
    pub fn new(label: types::Label<'_>, entries: &[types::BindGroupLayoutEntry]) -> Self {
        Self {
            label: label.map(Arc::from),
            entries: Arc::from(entries),
        }
    }
}

/// Buffer slice bound to a bind group slot.
#[derive(Clone)]
pub struct Dx12BufferBinding<'a> {
    pub buffer: &'a Dx12Buffer,
    pub offset: u64,
    pub size: Option<u64>,
}

/// Resource bound to a bind group entry (single resource or binding array).
pub enum Dx12BindingResource<'a> {
    Buffer(Dx12BufferBinding<'a>),
    BufferArray(&'a [Dx12BufferBinding<'a>]),
    TextureView(&'a Dx12TextureView),
    TextureViewArray(&'a [&'a Dx12TextureView]),
    Sampler(&'a Dx12Sampler),
    SamplerArray(&'a [&'a Dx12Sampler]),
    ExternalTexture {
        planes: [&'a Dx12TextureView; 3],
        params: &'a Dx12Buffer,
    },
}

/// One binding entry for [`Dx12BindGroupDescriptor`].
pub struct Dx12BindGroupEntry<'a> {
    pub binding: u32,
    pub resource: Dx12BindingResource<'a>,
}

/// Descriptor for creating a [`Dx12BindGroup`].
pub struct Dx12BindGroupDescriptor<'a> {
    pub label: types::Label<'a>,
    pub layout: &'a Dx12BindGroupLayout,
    pub entries: &'a [Dx12BindGroupEntry<'a>],
}

/// Dynamic buffer entry stored in exact `layout.entries` declaration order so `set_bind_group`
/// consumes `dynamic_offsets` matching `wgpu-hal`'s interleaved uniform/storage ABI and validates
/// alignment and buffer bounds before emitting root CBVs or offset constants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DynamicBufferEntry {
    Uniform {
        base_va: u64,
        base_offset: u64,
        bound_size: u64,
        buffer_size: u64,
    },
    Storage {
        base_offset: u64,
        bound_size: u64,
        buffer_size: u64,
    },
}

impl Default for DynamicBufferEntry {
    #[inline]
    fn default() -> Self {
        Self::Storage { base_offset: 0, bound_size: 0, buffer_size: 0 }
    }
}

/// Stack-inline capacity for transient bind-group creation scratch (covers Rune's 6-7 entry uber
/// and layer bind groups without heap allocation before spilling to `Vec`).
const INLINE_BIND_GROUP_SCRATCH: usize = 12;
/// Inline storage capacities inside [`Dx12BindGroupInner`] before spilling to `Vec`.
pub(crate) const INLINE_BIND_GROUP_BUFFERS: usize = 6;
pub(crate) const INLINE_BIND_GROUP_VIEWS: usize = 6;
pub(crate) const INLINE_BIND_GROUP_SAMPLERS: usize = 4;
pub(crate) const INLINE_BIND_GROUP_DYNAMIC_BUFFERS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Dx12BindingCounts {
    temp_cpu_handles: usize,
    cpu_handles: usize,
    samplers: usize,
    buffers: usize,
    dynamic_buffers: usize,
    views: usize,
}

impl Dx12BindingCounts {
    fn record(&mut self, ty: &types::BindingType, count: usize) {
        match ty {
            types::BindingType::Sampler(_) => {
                self.samplers = self.samplers.saturating_add(count);
            }
            types::BindingType::Buffer { ty, has_dynamic_offset, .. } => {
                self.buffers = self.buffers.saturating_add(count);
                if *has_dynamic_offset {
                    self.dynamic_buffers = self.dynamic_buffers.saturating_add(count);
                }
                if !(*has_dynamic_offset && matches!(ty, types::BufferBindingType::Uniform)) {
                    self.temp_cpu_handles = self.temp_cpu_handles.saturating_add(count);
                    self.cpu_handles = self.cpu_handles.saturating_add(count);
                }
            }
            types::BindingType::ExternalTexture => {
                self.views = self.views.saturating_add(count.saturating_mul(3));
                self.buffers = self.buffers.saturating_add(count);
                self.temp_cpu_handles = self.temp_cpu_handles.saturating_add(count);
                self.cpu_handles = self.cpu_handles.saturating_add(count.saturating_mul(4));
            }
            types::BindingType::Texture { .. } | types::BindingType::StorageTexture { .. } => {
                self.views = self.views.saturating_add(count);
                self.cpu_handles = self.cpu_handles.saturating_add(count);
            }
        }
    }

    fn finish(&mut self) {
        if self.samplers > 0 {
            self.temp_cpu_handles = self.temp_cpu_handles.saturating_add(1);
            self.cpu_handles = self.cpu_handles.saturating_add(1);
        }
    }
}

fn count_dx12_bindings(
    layout_entries: &[types::BindGroupLayoutEntry],
    entries: &[Dx12BindGroupEntry<'_>],
) -> Dx12BindingCounts {
    let mut counts = Dx12BindingCounts::default();
    for layout_entry in layout_entries {
        let expected = layout_entry.count.map_or(1, NonZeroU32::get) as usize;
        let Some(entry) = entries.iter().find(|e| e.binding == layout_entry.binding) else {
            continue;
        };
        let supplied = match &entry.resource {
            Dx12BindingResource::Buffer(_)
            | Dx12BindingResource::TextureView(_)
            | Dx12BindingResource::Sampler(_)
            | Dx12BindingResource::ExternalTexture { .. } => 1,
            Dx12BindingResource::BufferArray(arr) => arr.len(),
            Dx12BindingResource::TextureViewArray(arr) => arr.len(),
            Dx12BindingResource::SamplerArray(arr) => arr.len(),
        };
        let matched = if matches!(layout_entry.ty, types::BindingType::ExternalTexture) {
            usize::from(expected == 1 && supplied == 1)
        } else {
            expected.min(supplied)
        };
        counts.record(&layout_entry.ty, matched);
    }
    counts.finish();
    counts
}

/// RAII guard ensuring temporary CPU-only staging descriptors are freed on every return path.
struct TempCpuHandles<'a> {
    heaps: &'a DescriptorHeaps,
    handles: SmallBuf<CpuHandle, INLINE_BIND_GROUP_SCRATCH>,
    cursor: usize,
}

impl<'a> TempCpuHandles<'a> {
    fn with_capacity(heaps: &'a DescriptorHeaps, capacity: usize) -> Self {
        Self { heaps, handles: SmallBuf::with_capacity(capacity), cursor: 0 }
    }

    fn prealloc(
        heaps: &'a DescriptorHeaps,
        device: &ID3D12Device,
        count: usize,
    ) -> Result<Self, Dx12Error> {
        let mut this = Self::with_capacity(heaps, count);
        heaps.cbv_cpu.alloc_batch(device, count, &mut this.handles)?;
        Ok(this)
    }

    fn alloc(&mut self, device: &ID3D12Device) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE, Dx12Error> {
        if let Some(h) = self.handles.get(self.cursor) {
            let raw = h.raw;
            self.cursor += 1;
            return Ok(raw);
        }
        self.heaps.cbv_cpu.alloc_batch(device, 1, &mut self.handles)?;
        let raw = self.handles[self.cursor].raw;
        self.cursor += 1;
        Ok(raw)
    }
}

impl Drop for TempCpuHandles<'_> {
    fn drop(&mut self) {
        if self.handles.is_empty() {
            return;
        }
        core::mem::take(&mut self.handles).with_slice(|slice| {
            // SAFETY: each handle was freshly allocated from `self.heaps.cbv_cpu`, is freed once,
            // and is only copied synchronously via `CopyDescriptors` before drop.
            unsafe { self.heaps.cbv_cpu.free_batch(slice) };
        });
    }
}

#[doc(hidden)]
pub struct Dx12BindGroupInner {
    view_table: Option<DualHandle>,
    heaps: Arc<DescriptorHeaps>,
    pub(crate) layout_sig: Arc<[types::BindGroupLayoutEntry]>,
    pub(crate) dynamic_buffers: SmallVec<DynamicBufferEntry, INLINE_BIND_GROUP_DYNAMIC_BUFFERS>,
    _sampler_index_buffer: Option<Arc<SamplerIndexBuffer>>,
    pub(crate) buffers_to_bind:
        SmallBuf<(Dx12Buffer, D3D12_RESOURCE_STATES), INLINE_BIND_GROUP_BUFFERS>,
    pub(crate) views_to_bind:
        SmallBuf<(Dx12TextureView, D3D12_RESOURCE_STATES), INLINE_BIND_GROUP_VIEWS>,
    _samplers: SmallBuf<Dx12Sampler, INLINE_BIND_GROUP_SAMPLERS>,
}

impl Drop for Dx12BindGroupInner {
    fn drop(&mut self) {
        if let Some(handle) = self.view_table {
            // SAFETY: `handle` is uniquely owned by this `Dx12BindGroupInner`, freed once on drop,
            // and every in-flight command buffer retains a clone of `Dx12BindGroup` until fence completion.
            unsafe { self.heaps.general.free(handle) };
        }
    }
}

/// Concrete zero-vtable DX12 bind group.
///
/// Shares layout metadata, dynamic buffer entries, and retained bindings inside a single
/// `Arc<Dx12BindGroupInner>` while keeping `view_table` inline for deref-free pass binding.
#[derive(Clone)]
pub struct Dx12BindGroup {
    pub(crate) view_table: Option<DualHandle>,
    inner: Arc<Dx12BindGroupInner>,
}

impl Deref for Dx12BindGroup {
    type Target = Dx12BindGroupInner;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

const MAX_CBV_SIZE: u64 = 65_536;

fn validate_uniform_binding(bb: &Dx12BufferBinding<'_>, raw_size: u64) -> Result<u32, Dx12Error> {
    if !bb.buffer.usage.contains(types::BufferUsages::UNIFORM) {
        return Err(Dx12Error::InvalidArgument(
            "uniform buffer binding requires BufferUsages::UNIFORM".into(),
        ));
    }
    if bb.buffer.heap_type == D3D12_HEAP_TYPE_READBACK {
        return Err(Dx12Error::InvalidArgument(
            "uniform buffer binding cannot use a readback-heap buffer".into(),
        ));
    }
    let align = u64::from(D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT);
    if bb.offset % align != 0 {
        return Err(Dx12Error::InvalidArgument(
            "uniform buffer binding offset must be 256-byte aligned".into(),
        ));
    }
    if raw_size > MAX_CBV_SIZE {
        return Err(Dx12Error::InvalidArgument(format!(
            "uniform buffer binding size {raw_size} exceeds maximum {MAX_CBV_SIZE}"
        )));
    }
    let aligned = ((raw_size + (align - 1)) & !(align - 1)).max(align) as u32;
    if bb
        .offset
        .checked_add(u64::from(aligned))
        .is_none_or(|padded_end| padded_end > bb.buffer.aligned_size)
    {
        return Err(Dx12Error::InvalidArgument(
            "aligned uniform buffer binding range exceeds backing buffer size".into(),
        ));
    }
    Ok(aligned)
}

pub(super) fn storage_num_elements(
    offset: u64,
    raw_size: u64,
    buffer_size: u64,
    aligned_size: u64,
    dyn_off: bool,
) -> Result<u32, Dx12Error> {
    let view_bytes = if dyn_off { buffer_size.saturating_sub(offset) } else { raw_size };
    if view_bytes < 4 {
        return Err(Dx12Error::InvalidArgument(
            "storage buffer view must be at least 4 bytes".into(),
        ));
    }
    let elements = if dyn_off && view_bytes % 4 != 0 {
        let max_elements = aligned_size.saturating_sub(offset) / 4;
        view_bytes.div_ceil(4).min(max_elements)
    } else {
        view_bytes / 4
    };
    if elements == 0 {
        return Err(Dx12Error::InvalidArgument(
            "storage buffer view must contain at least one 32-bit element".into(),
        ));
    }
    u32::try_from(elements).map_err(|_| {
        Dx12Error::InvalidArgument("storage buffer view element count exceeds u32::MAX".into())
    })
}

fn validate_storage_binding(
    bb: &Dx12BufferBinding<'_>,
    raw_size: u64,
    read_only: bool,
    dyn_off: bool,
) -> Result<u32, Dx12Error> {
    if !bb.buffer.usage.contains(types::BufferUsages::STORAGE) {
        return Err(Dx12Error::InvalidArgument(
            "storage buffer binding requires BufferUsages::STORAGE".into(),
        ));
    }
    if !read_only && bb.buffer.heap_type != D3D12_HEAP_TYPE_DEFAULT {
        return Err(Dx12Error::InvalidArgument(
            "read-write storage buffer binding requires a default-heap buffer".into(),
        ));
    } else if bb.buffer.heap_type == D3D12_HEAP_TYPE_READBACK {
        return Err(Dx12Error::InvalidArgument(
            "read-only storage buffer binding cannot use a readback-heap buffer".into(),
        ));
    }
    if bb.offset % 4 != 0 || raw_size % 4 != 0 {
        return Err(Dx12Error::InvalidArgument(
            "storage buffer binding offset and size must be 4-byte aligned".into(),
        ));
    }
    storage_num_elements(bb.offset, raw_size, bb.buffer.size(), bb.buffer.aligned_size, dyn_off)
}

fn push_buffer_descriptor(
    device: &ID3D12Device,
    temp: &mut TempCpuHandles<'_>,
    cpu_handles: &mut SmallVec<D3D12_CPU_DESCRIPTOR_HANDLE, INLINE_BIND_GROUP_SCRATCH>,
    dynamic_buffers: &mut SmallVec<DynamicBufferEntry, INLINE_BIND_GROUP_DYNAMIC_BUFFERS>,
    buffers_to_bind: &mut SmallBuf<(Dx12Buffer, D3D12_RESOURCE_STATES), INLINE_BIND_GROUP_BUFFERS>,
    ty: types::BufferBindingType,
    has_dynamic_offset: bool,
    bb: &Dx12BufferBinding<'_>,
) -> Result<(), Dx12Error> {
    if bb.offset > bb.buffer.size() {
        return Err(Dx12Error::InvalidArgument("buffer binding offset exceeds buffer size".into()));
    }
    let raw_size = bb.size.unwrap_or_else(|| bb.buffer.size().saturating_sub(bb.offset));
    if raw_size == 0 {
        return Err(Dx12Error::InvalidArgument("buffer binding size must be non-zero".into()));
    }
    let end = bb
        .offset
        .checked_add(raw_size)
        .ok_or_else(|| Dx12Error::InvalidArgument("buffer binding range overflow".into()))?;
    if end > bb.buffer.size() {
        return Err(Dx12Error::InvalidArgument("buffer binding range exceeds buffer size".into()));
    }
    match (ty, has_dynamic_offset) {
        (types::BufferBindingType::Uniform, true) => {
            let _aligned = validate_uniform_binding(bb, raw_size)?;
            dynamic_buffers.push(DynamicBufferEntry::Uniform {
                base_va: bb.buffer.gpu_va + bb.offset,
                base_offset: bb.offset,
                bound_size: raw_size,
                buffer_size: bb.buffer.size(),
            });
            buffers_to_bind.push((bb.buffer.clone(), D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER));
        }
        (types::BufferBindingType::Uniform, false) => {
            let aligned = validate_uniform_binding(bb, raw_size)?;
            let raw = temp.alloc(device)?;
            let cbv = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                BufferLocation: bb.buffer.gpu_va + bb.offset,
                SizeInBytes: aligned,
            };
            // SAFETY: `cbv` describes a valid 256-byte-aligned slice of `bb.buffer`.
            unsafe { device.CreateConstantBufferView(Some(&cbv), raw) };
            cpu_handles.push(raw);
            buffers_to_bind.push((bb.buffer.clone(), D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER));
        }
        (types::BufferBindingType::Storage { read_only: true }, dyn_off) => {
            let num_elements = validate_storage_binding(bb, raw_size, true, dyn_off)?;
            if dyn_off {
                dynamic_buffers.push(DynamicBufferEntry::Storage {
                    base_offset: bb.offset,
                    bound_size: raw_size,
                    buffer_size: bb.buffer.size(),
                });
            }
            let raw = temp.alloc(device)?;
            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: bb.offset / 4,
                        NumElements: num_elements,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            // SAFETY: valid raw buffer SRV into live `bb.buffer`.
            unsafe { device.CreateShaderResourceView(&bb.buffer.resource, Some(&srv), raw) };
            cpu_handles.push(raw);
            buffers_to_bind.push((
                bb.buffer.clone(),
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                    | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            ));
        }
        (types::BufferBindingType::Storage { read_only: false }, dyn_off) => {
            let num_elements = validate_storage_binding(bb, raw_size, false, dyn_off)?;
            if dyn_off {
                dynamic_buffers.push(DynamicBufferEntry::Storage {
                    base_offset: bb.offset,
                    bound_size: raw_size,
                    buffer_size: bb.buffer.size(),
                });
            }
            let raw = temp.alloc(device)?;
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: bb.offset / 4,
                        NumElements: num_elements,
                        StructureByteStride: 0,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    },
                },
            };
            // SAFETY: valid raw buffer UAV into live `bb.buffer`.
            unsafe { device.CreateUnorderedAccessView(&bb.buffer.resource, None, Some(&uav), raw) };
            cpu_handles.push(raw);
            buffers_to_bind.push((bb.buffer.clone(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
        }
    }
    Ok(())
}

impl Dx12BindGroup {
    #[inline]
    pub(crate) fn identity(&self) -> usize {
        Arc::as_ptr(&self.inner).addr()
    }

    pub(crate) fn new(
        device: &ID3D12Device,
        heaps: &Arc<DescriptorHeaps>,
        desc: &Dx12BindGroupDescriptor<'_>,
    ) -> Result<Self, Dx12Error> {
        if desc.entries.len() != desc.layout.entries.len() {
            return Err(Dx12Error::InvalidArgument(format!(
                "bind group entry count {} != layout entry count {}",
                desc.entries.len(),
                desc.layout.entries.len()
            )));
        }
        for (i, entry) in desc.layout.entries.iter().enumerate() {
            if desc.layout.entries[i + 1..].iter().any(|other| other.binding == entry.binding) {
                return Err(Dx12Error::InvalidArgument(format!(
                    "duplicate binding {} in bind group layout",
                    entry.binding
                )));
            }
        }
        for (i, entry) in desc.entries.iter().enumerate() {
            if desc.entries[i + 1..].iter().any(|other| other.binding == entry.binding) {
                return Err(Dx12Error::InvalidArgument(format!(
                    "duplicate binding {} in bind group entries",
                    entry.binding
                )));
            }
        }
        let counts = count_dx12_bindings(&desc.layout.entries, desc.entries);
        let mut cpu_handles: SmallVec<D3D12_CPU_DESCRIPTOR_HANDLE, INLINE_BIND_GROUP_SCRATCH> =
            SmallVec::with_capacity(counts.cpu_handles);
        let mut temp = TempCpuHandles::prealloc(heaps, device, counts.temp_cpu_handles)?;
        let mut sampler_indices: SmallVec<u32, INLINE_BIND_GROUP_SCRATCH> =
            SmallVec::with_capacity(counts.samplers);
        let mut dynamic_buffers: SmallVec<DynamicBufferEntry, INLINE_BIND_GROUP_DYNAMIC_BUFFERS> =
            SmallVec::with_capacity(counts.dynamic_buffers);
        let mut keep_samplers: SmallBuf<Dx12Sampler, INLINE_BIND_GROUP_SAMPLERS> =
            SmallBuf::with_capacity(counts.samplers);
        let mut buffers_to_bind:
            SmallBuf<(Dx12Buffer, D3D12_RESOURCE_STATES), INLINE_BIND_GROUP_BUFFERS> =
            SmallBuf::with_capacity(counts.buffers);
        let mut views_to_bind:
            SmallBuf<(Dx12TextureView, D3D12_RESOURCE_STATES), INLINE_BIND_GROUP_VIEWS> =
            SmallBuf::with_capacity(counts.views);

        for layout_entry in desc.layout.entries.iter() {
            let expected_count = layout_entry.count.map_or(1, NonZeroU32::get) as usize;
            let entry = desc
                .entries
                .iter()
                .find(|e| e.binding == layout_entry.binding)
                .ok_or_else(|| {
                    Dx12Error::InvalidArgument(format!(
                        "bind group missing binding {}",
                        layout_entry.binding
                    ))
                })?;

            match (&layout_entry.ty, &entry.resource) {
                (types::BindingType::Sampler(_), Dx12BindingResource::Sampler(s))
                    if expected_count == 1 =>
                {
                    sampler_indices.push(s.heap_index);
                    keep_samplers.push((*s).clone());
                }
                (types::BindingType::Sampler(_), Dx12BindingResource::SamplerArray(arr)) => {
                    if arr.len() != expected_count {
                        return Err(Dx12Error::InvalidArgument(format!(
                            "sampler array binding {} length {} != expected {}",
                            layout_entry.binding, arr.len(), expected_count
                        )));
                    }
                    for s in *arr {
                        sampler_indices.push(s.heap_index);
                        keep_samplers.push((*s).clone());
                    }
                }
                (
                    types::BindingType::Buffer { ty, has_dynamic_offset, .. },
                    Dx12BindingResource::Buffer(bb),
                ) if expected_count == 1 => {
                    push_buffer_descriptor(
                        device, &mut temp, &mut cpu_handles, &mut dynamic_buffers,
                        &mut buffers_to_bind, *ty, *has_dynamic_offset, bb,
                    )?;
                }
                (
                    types::BindingType::Buffer { ty, has_dynamic_offset, .. },
                    Dx12BindingResource::BufferArray(arr),
                ) => {
                    if arr.len() != expected_count {
                        return Err(Dx12Error::InvalidArgument(format!(
                            "buffer array binding {} length {} != expected {}",
                            layout_entry.binding, arr.len(), expected_count
                        )));
                    }
                    for bb in *arr {
                        push_buffer_descriptor(
                            device, &mut temp, &mut cpu_handles, &mut dynamic_buffers,
                            &mut buffers_to_bind, *ty, *has_dynamic_offset, bb,
                        )?;
                    }
                }
                (
                    types::BindingType::ExternalTexture,
                    Dx12BindingResource::ExternalTexture { planes, params },
                ) if expected_count == 1 => {
                    for tv in planes {
                        let srv = tv.srv().ok_or_else(|| {
                            Dx12Error::InvalidArgument("external texture plane lacks SRV".into())
                        })?;
                        cpu_handles.push(srv);
                        views_to_bind.push((
                            (*tv).clone(),
                            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                                | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        ));
                    }
                    let params_binding = Dx12BufferBinding {
                        buffer: params,
                        offset: 0,
                        size: Some(params.size()),
                    };
                    push_buffer_descriptor(
                        device,
                        &mut temp,
                        &mut cpu_handles,
                        &mut dynamic_buffers,
                        &mut buffers_to_bind,
                        types::BufferBindingType::Uniform,
                        false,
                        &params_binding,
                    )?;
                }
                (types::BindingType::Texture { .. }, Dx12BindingResource::TextureView(tv))
                    if expected_count == 1 =>
                {
                    let srv = tv.srv().ok_or_else(|| {
                        Dx12Error::InvalidArgument("texture view lacks TEXTURE_BINDING SRV".into())
                    })?;
                    cpu_handles.push(srv);
                    views_to_bind.push((
                        (*tv).clone(),
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    ));
                }
                (types::BindingType::Texture { .. }, Dx12BindingResource::TextureViewArray(arr)) => {
                    if arr.len() != expected_count {
                        return Err(Dx12Error::InvalidArgument(format!(
                            "texture array binding {} length {} != expected {}",
                            layout_entry.binding, arr.len(), expected_count
                        )));
                    }
                    for tv in *arr {
                        let srv = tv.srv().ok_or_else(|| {
                            Dx12Error::InvalidArgument("texture view lacks TEXTURE_BINDING SRV".into())
                        })?;
                        cpu_handles.push(srv);
                        views_to_bind.push((
                            (*tv).clone(),
                            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                                | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        ));
                    }
                }
                (types::BindingType::StorageTexture { .. }, Dx12BindingResource::TextureView(tv))
                    if expected_count == 1 =>
                {
                    let uav = tv.uav().ok_or_else(|| {
                        Dx12Error::InvalidArgument("texture view lacks STORAGE_BINDING UAV".into())
                    })?;
                    cpu_handles.push(uav);
                    views_to_bind.push(((*tv).clone(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
                }
                (
                    types::BindingType::StorageTexture { .. },
                    Dx12BindingResource::TextureViewArray(arr),
                ) => {
                    if arr.len() != expected_count {
                        return Err(Dx12Error::InvalidArgument(format!(
                            "storage texture array binding {} length {} != expected {}",
                            layout_entry.binding, arr.len(), expected_count
                        )));
                    }
                    for tv in *arr {
                        let uav = tv.uav().ok_or_else(|| {
                            Dx12Error::InvalidArgument("texture view lacks STORAGE_BINDING UAV".into())
                        })?;
                        cpu_handles.push(uav);
                        views_to_bind.push(((*tv).clone(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
                    }
                }
                _ => {
                    return Err(Dx12Error::InvalidArgument(format!(
                        "mismatched resource type or array count at binding {}",
                        layout_entry.binding
                    )));
                }
            }
        }

        let sampler_index_buffer = if !sampler_indices.is_empty() {
            let sib = heaps.sampler_index_cache.get_or_create(device, sampler_indices.as_slice())?;
            let raw = temp.alloc(device)?;
            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: sampler_indices.len() as u32,
                        StructureByteStride: 4,
                        Flags: D3D12_BUFFER_SRV_FLAG_NONE,
                    },
                },
            };
            // SAFETY: valid structured buffer SRV over live `sib.resource`.
            unsafe { device.CreateShaderResourceView(&sib.resource, Some(&srv), raw) };
            cpu_handles.push(raw);
            Some(sib)
        } else {
            None
        };

        let view_table = if !cpu_handles.is_empty() {
            // SAFETY: every handle in `cpu_handles` belongs to live `temp` or `views_to_bind`
            // CPU-only CBV/SRV/UAV descriptors on `device`.
            Some(unsafe { heaps.upload_view_table(device, cpu_handles.as_slice())? })
        } else {
            None
        };
        drop(temp);

        Ok(Self {
            view_table,
            inner: Arc::new(Dx12BindGroupInner {
                view_table,
                heaps: Arc::clone(heaps),
                layout_sig: Arc::clone(&desc.layout.entries),
                dynamic_buffers,
                _sampler_index_buffer: sampler_index_buffer,
                buffers_to_bind,
                views_to_bind,
                _samplers: keep_samplers,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dx12::{Dx12Device, Dx12Instance, Dx12Queue};
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages,
        DeviceDescriptor, InstanceFlags, SamplerBindingType, SamplerDescriptor, ShaderStages,
        TextureSampleType, TextureViewDimension,
    };

    fn open_warp() -> Option<(Dx12Instance, Dx12Device, Dx12Queue)> {
        let instance = Dx12Instance::new(InstanceFlags::empty()).ok()?;
        let adapter = instance.request_warp_adapter().ok()?;
        let (device, queue) = adapter.request_device(&DeviceDescriptor::default()).ok()?;
        Some((instance, device, queue))
    }

    #[test]
    fn dx12_binding_counts_and_scratch_spill_boundaries() {
        let mut empty = Dx12BindingCounts::default();
        empty.finish();
        assert_eq!(empty, Dx12BindingCounts::default());

        // Uber-like 7-binding layout: 1 dynamic UBO, 2 static UBOs, 1 dynamic storage,
        // 2 sampled textures, 1 sampler (+1 temp/cpu descriptor for sampler index buffer).
        let mut uber = Dx12BindingCounts::default();
        uber.record(
            &BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: None,
            },
            1,
        );
        uber.record(
            &BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            2,
        );
        uber.record(
            &BindingType::Buffer {
                ty: BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: true,
                min_binding_size: None,
            },
            1,
        );
        uber.record(
            &BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            2,
        );
        uber.record(&BindingType::Sampler(SamplerBindingType::Filtering), 1);
        uber.finish();
        assert_eq!(
            uber,
            Dx12BindingCounts {
                temp_cpu_handles: 4,
                cpu_handles: 6,
                samplers: 1,
                buffers: 4,
                dynamic_buffers: 2,
                views: 2,
            }
        );

        let mut ext = Dx12BindingCounts::default();
        ext.record(&BindingType::ExternalTexture, 1);
        ext.finish();
        assert_eq!(
            ext,
            Dx12BindingCounts {
                temp_cpu_handles: 1,
                cpu_handles: 4,
                samplers: 0,
                buffers: 1,
                dynamic_buffers: 0,
                views: 3,
            }
        );

        // Verify inline/spill boundary for `SmallVec` and `SmallBuf` scratch containers and FIFO drain.
        for n in [0usize, 7, INLINE_BIND_GROUP_SCRATCH, 16] {
            let mut cpu: SmallVec<D3D12_CPU_DESCRIPTOR_HANDLE, INLINE_BIND_GROUP_SCRATCH> =
                SmallVec::with_capacity(n);
            let mut smp: SmallVec<u32, INLINE_BIND_GROUP_SCRATCH> = SmallVec::with_capacity(n);
            let mut tmp: SmallBuf<CpuHandle, INLINE_BIND_GROUP_SCRATCH> =
                SmallBuf::with_capacity(n);
            for i in 0..n {
                cpu.push(D3D12_CPU_DESCRIPTOR_HANDLE { ptr: i + 1 });
                smp.push(i as u32);
                tmp.push(CpuHandle {
                    raw: D3D12_CPU_DESCRIPTOR_HANDLE { ptr: i + 1 },
                    heap_index: 0,
                    slot_index: i as u32,
                });
            }
            let spilled = n > INLINE_BIND_GROUP_SCRATCH;
            assert_eq!(cpu.spilled(), spilled);
            assert_eq!(smp.spilled(), spilled);
            assert_eq!(tmp.spilled(), spilled);
            let drained: Vec<u32> = core::mem::take(&mut tmp).into_iter().map(|h| h.slot_index).collect();
            assert_eq!(drained, (0..n as u32).collect::<Vec<_>>());
            assert!(tmp.is_empty());
        }
    }

    #[test]
    fn dx12_bind_group_layout_and_handle_are_compact() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Dx12BindGroup>();
        assert_send_sync::<Dx12BindGroupLayout>();
        assert_eq!(size_of::<Option<Dx12BindGroup>>(), size_of::<Dx12BindGroup>());
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<Dx12BindGroup>(), 40);
            assert_eq!(size_of::<Dx12BindGroupLayout>(), 32);
        }

        for n in [0usize, 4, 5, 6, 7] {
            let mut bufs = SmallBuf::<u8, INLINE_BIND_GROUP_BUFFERS>::with_capacity(n);
            let mut views = SmallBuf::<u8, INLINE_BIND_GROUP_VIEWS>::with_capacity(n);
            let mut smps = SmallBuf::<u8, INLINE_BIND_GROUP_SAMPLERS>::with_capacity(n);
            let mut dyns =
                SmallVec::<DynamicBufferEntry, INLINE_BIND_GROUP_DYNAMIC_BUFFERS>::with_capacity(n);
            for i in 0..n {
                bufs.push(i as u8);
                views.push(i as u8);
                smps.push(i as u8);
                dyns.push(DynamicBufferEntry::default());
            }
            assert_eq!(bufs.spilled(), n > INLINE_BIND_GROUP_BUFFERS);
            assert_eq!(views.spilled(), n > INLINE_BIND_GROUP_VIEWS);
            assert_eq!(smps.spilled(), n > INLINE_BIND_GROUP_SAMPLERS);
            assert_eq!(dyns.spilled(), n > INLINE_BIND_GROUP_DYNAMIC_BUFFERS);
        }

        let entry = BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::VERTEX,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let bgl = Dx12BindGroupLayout::new(Some("compact"), &[entry]);
        let cloned = bgl.clone();
        assert!(Arc::ptr_eq(&bgl.entries, &cloned.entries));
        assert!(Arc::ptr_eq(
            bgl.label.as_ref().expect("label"),
            cloned.label.as_ref().expect("cloned label"),
        ));
        assert_eq!(cloned.label.as_deref(), Some("compact"));
    }

    #[test]
    fn dx12_bind_group_inline_spill_and_raii_cleanup() {
        let Some((_instance, device, _queue)) = open_warp() else { return };
        let ubo = device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 512,
                usage: BufferUsages::UNIFORM,
                mapped_at_creation: false,
            })
            .expect("create uniform buffer");
        let storage = device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 256,
                usage: BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
            .expect("create storage buffer");
        let sampler = device.create_sampler(&SamplerDescriptor::default()).expect("create sampler");
        let ubo_entry = |binding, visibility, has_dynamic_offset| BindGroupLayoutEntry {
            binding,
            visibility,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset,
                min_binding_size: None,
            },
            count: None,
        };
        let smp_entry = |binding, visibility| BindGroupLayoutEntry {
            binding,
            visibility,
            ty: BindingType::Sampler(SamplerBindingType::Filtering),
            count: None,
        };

        // 0 bindings: all inline persistent containers stay empty without spilling.
        let bgl0 = device.create_bind_group_layout(None, &[]);
        let bg0 = device
            .create_bind_group(&Dx12BindGroupDescriptor { label: None, layout: &bgl0, entries: &[] })
            .expect("bg0");
        assert!(bg0.view_table.is_none());
        assert!(bg0.buffers_to_bind.is_empty() && !bg0.buffers_to_bind.spilled());
        assert!(bg0.views_to_bind.is_empty() && !bg0.views_to_bind.spilled());
        assert!(bg0.inner._samplers.is_empty() && !bg0.inner._samplers.spilled());
        assert!(bg0.dynamic_buffers.is_empty() && !bg0.dynamic_buffers.spilled());

        // 7 bindings (uber-like layout) supplied out of order; dynamic buffers keep layout order.
        let bgl7 = device.create_bind_group_layout(
            None,
            &[
                ubo_entry(0, ShaderStages::VERTEX, true),
                ubo_entry(1, ShaderStages::FRAGMENT, true),
                ubo_entry(2, ShaderStages::VERTEX, false),
                BindGroupLayoutEntry {
                    binding: 3,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                smp_entry(4, ShaderStages::FRAGMENT),
                smp_entry(5, ShaderStages::FRAGMENT),
                smp_entry(6, ShaderStages::FRAGMENT),
            ],
        );
        let bg7 = device
            .create_bind_group(&Dx12BindGroupDescriptor {
                label: None,
                layout: &bgl7,
                entries: &[
                    Dx12BindGroupEntry { binding: 5, resource: Dx12BindingResource::Sampler(&sampler) },
                    Dx12BindGroupEntry {
                        binding: 1,
                        resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                            buffer: &ubo,
                            offset: 0,
                            size: Some(64),
                        }),
                    },
                    Dx12BindGroupEntry { binding: 6, resource: Dx12BindingResource::Sampler(&sampler) },
                    Dx12BindGroupEntry {
                        binding: 3,
                        resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                            buffer: &storage,
                            offset: 0,
                            size: Some(64),
                        }),
                    },
                    Dx12BindGroupEntry {
                        binding: 2,
                        resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                            buffer: &ubo,
                            offset: 0,
                            size: Some(64),
                        }),
                    },
                    Dx12BindGroupEntry {
                        binding: 0,
                        resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                            buffer: &ubo,
                            offset: 0,
                            size: Some(128),
                        }),
                    },
                    Dx12BindGroupEntry { binding: 4, resource: Dx12BindingResource::Sampler(&sampler) },
                ],
            })
            .expect("bg7");
        assert_eq!(
            (bg7.buffers_to_bind.len(), bg7.buffers_to_bind.capacity()),
            (4, INLINE_BIND_GROUP_BUFFERS)
        );
        assert!(!bg7.buffers_to_bind.spilled());
        assert_eq!(
            (bg7.inner._samplers.len(), bg7.inner._samplers.capacity()),
            (3, INLINE_BIND_GROUP_SAMPLERS)
        );
        assert!(!bg7.inner._samplers.spilled());
        assert!(bg7.views_to_bind.is_empty() && !bg7.views_to_bind.spilled());
        assert_eq!(
            (bg7.dynamic_buffers.len(), bg7.dynamic_buffers.capacity()),
            (2, INLINE_BIND_GROUP_DYNAMIC_BUFFERS)
        );
        assert!(!bg7.dynamic_buffers.spilled());
        let bg7_clone = bg7.clone();
        assert!(Arc::ptr_eq(&bg7.inner, &bg7_clone.inner));
        assert_eq!(bg7.identity(), bg7_clone.identity());
        assert!(Arc::ptr_eq(&bg7.layout_sig, &bgl7.entries));
        assert!(matches!(
            bg7.dynamic_buffers.as_ref(),
            [
                DynamicBufferEntry::Uniform { bound_size: 128, .. },
                DynamicBufferEntry::Uniform { bound_size: 64, .. },
            ]
        ));

        // 16 static UBOs (> 12 spill for `TempCpuHandles::handles` and `cpu_handles`).
        let layout16_buf: Vec<_> = (0..16u32)
            .map(|i| ubo_entry(i, if i < 8 { ShaderStages::VERTEX } else { ShaderStages::FRAGMENT }, false))
            .collect();
        let entries16_buf: Vec<_> = (0..16u32)
            .map(|i| Dx12BindGroupEntry {
                binding: i,
                resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                    buffer: &ubo,
                    offset: 0,
                    size: Some(64),
                }),
            })
            .collect();
        let bgl16_buf = device.create_bind_group_layout(None, &layout16_buf);
        let bg16_buf = device
            .create_bind_group(&Dx12BindGroupDescriptor {
                label: None,
                layout: &bgl16_buf,
                entries: &entries16_buf,
            })
            .expect("bg16_buf");
        assert_eq!((bg16_buf.buffers_to_bind.len(), bg16_buf.buffers_to_bind.capacity()), (16, 16));
        assert!(bg16_buf.buffers_to_bind.spilled());
        assert!(bg16_buf.views_to_bind.is_empty() && !bg16_buf.views_to_bind.spilled());
        assert!(bg16_buf.inner._samplers.is_empty() && !bg16_buf.inner._samplers.spilled());
        assert!(bg16_buf.dynamic_buffers.is_empty() && !bg16_buf.dynamic_buffers.spilled());

        // 16 samplers (> 12 spill for `sampler_indices`).
        let layout16_smp: Vec<_> = (0..16u32)
            .map(|i| smp_entry(i, if i < 8 { ShaderStages::VERTEX } else { ShaderStages::FRAGMENT }))
            .collect();
        let entries16_smp: Vec<_> = (0..16u32)
            .map(|i| Dx12BindGroupEntry {
                binding: i,
                resource: Dx12BindingResource::Sampler(&sampler),
            })
            .collect();
        let bgl16_smp = device.create_bind_group_layout(None, &layout16_smp);
        let bg16_smp = device
            .create_bind_group(&Dx12BindGroupDescriptor {
                label: None,
                layout: &bgl16_smp,
                entries: &entries16_smp,
            })
            .expect("bg16_smp");
        assert_eq!((bg16_smp.inner._samplers.len(), bg16_smp.inner._samplers.capacity()), (16, 16));
        assert!(bg16_smp.inner._samplers.spilled());
        assert!(bg16_smp.buffers_to_bind.is_empty() && !bg16_smp.buffers_to_bind.spilled());
        assert!(bg16_smp.views_to_bind.is_empty() && !bg16_smp.views_to_bind.spilled());
        assert!(bg16_smp.dynamic_buffers.is_empty() && !bg16_smp.dynamic_buffers.spilled());

        // Duplicate binding rejection (spilled).
        let mut dup16_entries = entries16_buf;
        dup16_entries[15].binding = 3;
        let dup_res = device.create_bind_group(&Dx12BindGroupDescriptor {
            label: None,
            layout: &bgl16_buf,
            entries: &dup16_entries,
        });
        assert!(matches!(dup_res, Err(Dx12Error::InvalidArgument(_))));

        // Early error after allocating > 12 temporary CPU descriptors returns all 15 slots to
        // `cbv_cpu` via RAII so the next 15 allocations reuse the exact same slot set.
        let before_general = device.heaps.stats().general_allocated;
        let mut probe_before = TempCpuHandles::with_capacity(&device.heaps, 15);
        for _ in 0..15 {
            probe_before.alloc(&device.raw).expect("alloc cbv_cpu probe before");
        }
        assert!(probe_before.handles.spilled());
        let mut expected_slots: Vec<(usize, u32)> =
            probe_before.handles.iter().map(|h| (h.heap_index, h.slot_index)).collect();
        expected_slots.sort_unstable();
        drop(probe_before);
        let before_cbv_heaps = device.heaps.cbv_cpu.heap_count();

        let mut fail16_entries: Vec<_> = (0..16u32)
            .map(|i| Dx12BindGroupEntry {
                binding: i,
                resource: Dx12BindingResource::Buffer(Dx12BufferBinding {
                    buffer: &ubo,
                    offset: if i == 15 { 1 } else { 0 },
                    size: Some(64),
                }),
            })
            .collect();
        fail16_entries.reverse();
        let fail_res = device.create_bind_group(&Dx12BindGroupDescriptor {
            label: None,
            layout: &bgl16_buf,
            entries: &fail16_entries,
        });
        assert!(matches!(fail_res, Err(Dx12Error::InvalidArgument(_))));

        let mut probe_after = TempCpuHandles::with_capacity(&device.heaps, 15);
        for _ in 0..15 {
            probe_after.alloc(&device.raw).expect("alloc cbv_cpu probe after");
        }
        assert!(probe_after.handles.spilled());
        let mut actual_slots: Vec<(usize, u32)> =
            probe_after.handles.iter().map(|h| (h.heap_index, h.slot_index)).collect();
        actual_slots.sort_unstable();
        drop(probe_after);
        assert_eq!(actual_slots, expected_slots);
        assert_eq!(device.heaps.cbv_cpu.heap_count(), before_cbv_heaps);
        assert_eq!(device.heaps.stats().general_allocated, before_general);
    }
}
