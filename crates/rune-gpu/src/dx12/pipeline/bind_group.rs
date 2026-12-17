//! Concrete `Dx12BindGroupLayout` and `Dx12BindGroup` creation with binding arrays,
//! declaration-order dynamic buffers, and RAII temporary descriptor guards.

#![allow(unsafe_code)]

use std::num::NonZeroU32;
use std::sync::Arc;

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN};

use crate::dx12::descriptor_heap::{CpuHandle, DescriptorHeaps, DualHandle, SamplerIndexBuffer};
use crate::dx12::upload::{Dx12Buffer, Dx12Sampler, Dx12TextureView};
use crate::dx12::Dx12Error;
use crate::types;

/// Concrete bind group layout storing entries in caller-declared order.
#[derive(Clone, Debug)]
pub struct Dx12BindGroupLayout {
    pub label: Option<String>,
    pub entries: Vec<types::BindGroupLayoutEntry>,
    pub(crate) sig: Arc<[types::BindGroupLayoutEntry]>,
}

impl Dx12BindGroupLayout {
    pub fn new(label: types::Label<'_>, entries: &[types::BindGroupLayoutEntry]) -> Self {
        Self {
            label: label.map(str::to_owned),
            entries: entries.to_vec(),
            sig: Arc::from(entries),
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

/// RAII guard ensuring temporary CPU-only staging descriptors are freed on every return path.
struct TempCpuHandles<'a> {
    heaps: &'a DescriptorHeaps,
    handles: Vec<CpuHandle>,
}

impl<'a> TempCpuHandles<'a> {
    fn new(heaps: &'a DescriptorHeaps) -> Self {
        Self { heaps, handles: Vec::new() }
    }

    fn alloc(&mut self, device: &ID3D12Device) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE, Dx12Error> {
        let h = self.heaps.cbv_cpu.alloc(device)?;
        let raw = h.raw;
        self.handles.push(h);
        Ok(raw)
    }
}

impl Drop for TempCpuHandles<'_> {
    fn drop(&mut self) {
        for h in self.handles.drain(..) {
            // SAFETY: each handle was freshly allocated in `TempCpuHandles::alloc`, is freed once,
            // and is only copied synchronously via `CopyDescriptors` before drop.
            unsafe { self.heaps.cbv_cpu.free(h) };
        }
    }
}

struct Dx12BindGroupInner {
    view_table: Option<DualHandle>,
    heaps: Arc<DescriptorHeaps>,
    _sampler_index_buffer: Option<Arc<SamplerIndexBuffer>>,
    _buffers: Vec<Dx12Buffer>,
    _views: Vec<Dx12TextureView>,
    _samplers: Vec<Dx12Sampler>,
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
#[derive(Clone)]
pub struct Dx12BindGroup {
    pub(crate) view_table: Option<DualHandle>,
    pub(crate) layout_sig: Arc<[types::BindGroupLayoutEntry]>,
    pub(crate) dynamic_buffers: Arc<[DynamicBufferEntry]>,
    pub(crate) buffers_to_bind: Arc<[(Dx12Buffer, D3D12_RESOURCE_STATES)]>,
    pub(crate) views_to_bind: Arc<[(Dx12TextureView, D3D12_RESOURCE_STATES)]>,
    _inner: Arc<Dx12BindGroupInner>,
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
    cpu_handles: &mut Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    dynamic_buffers: &mut Vec<DynamicBufferEntry>,
    buffers_to_bind: &mut Vec<(Dx12Buffer, D3D12_RESOURCE_STATES)>,
    keep_buffers: &mut Vec<Dx12Buffer>,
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
    keep_buffers.push(bb.buffer.clone());
    Ok(())
}

impl Dx12BindGroup {
    #[inline]
    pub(crate) fn identity(&self) -> usize {
        Arc::as_ptr(&self._inner).addr()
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
        let mut cpu_handles = Vec::new();
        let mut temp = TempCpuHandles::new(heaps);
        let mut sampler_indices = Vec::new();
        let mut dynamic_buffers = Vec::new();
        let mut keep_buffers = Vec::new();
        let mut keep_views = Vec::new();
        let mut keep_samplers = Vec::new();
        let mut buffers_to_bind = Vec::new();
        let mut views_to_bind = Vec::new();

        for layout_entry in &desc.layout.entries {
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
                        &mut buffers_to_bind, &mut keep_buffers, *ty, *has_dynamic_offset, bb,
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
                            &mut buffers_to_bind, &mut keep_buffers, *ty, *has_dynamic_offset, bb,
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
                        keep_views.push((*tv).clone());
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
                        &mut keep_buffers,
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
                    keep_views.push((*tv).clone());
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
                        keep_views.push((*tv).clone());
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
                    keep_views.push((*tv).clone());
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
                        keep_views.push((*tv).clone());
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
            let sib = heaps.sampler_index_cache.get_or_create(device, &sampler_indices)?;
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
            // SAFETY: every handle in `cpu_handles` belongs to live `temp` or `keep_views`
            // CPU-only CBV/SRV/UAV descriptors on `device`.
            Some(unsafe { heaps.upload_view_table(device, &cpu_handles)? })
        } else {
            None
        };
        drop(temp);

        Ok(Self {
            view_table,
            layout_sig: Arc::clone(&desc.layout.sig),
            dynamic_buffers: dynamic_buffers.into(),
            buffers_to_bind: buffers_to_bind.into(),
            views_to_bind: views_to_bind.into(),
            _inner: Arc::new(Dx12BindGroupInner {
                view_table,
                heaps: Arc::clone(heaps),
                _sampler_index_buffer: sampler_index_buffer,
                _buffers: keep_buffers,
                _views: keep_views,
                _samplers: keep_samplers,
            }),
        })
    }
}
