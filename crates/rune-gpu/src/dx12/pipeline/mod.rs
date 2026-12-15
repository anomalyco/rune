//! Deterministic D3D12 Root Signature matching ALL precompiled Rune `.dxbc` shaders and
//! concrete `Dx12BindGroupLayout` / `Dx12BindGroup` / `Dx12PipelineLayout` types.

#![allow(unsafe_code)]

mod pso;

pub use pso::{
    DX12_PSO_LOCK, Dx12ComputePipeline, Dx12ComputePipelineDescriptor, Dx12FragmentState,
    Dx12RenderPipeline, Dx12RenderPipelineDescriptor, Dx12VertexState,
};

use std::num::NonZeroU32;
use std::ptr;
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN};

use crate::dx12::descriptor_heap::{DescriptorHeaps, DualHandle, SamplerIndexBuffer};
use crate::dx12::device::D3d12Lib;
use crate::dx12::shader::RootSignatureBindings;
use crate::dx12::upload::{Dx12Buffer, Dx12Sampler, Dx12TextureView};
use crate::dx12::{Dx12Error, map_shader_visibility, set_debug_name};
use crate::types;

/// Maximum bind groups supported by Rune's D3D12 root signature ABI.
pub const MAX_BIND_GROUPS: usize = 4;

/// Concrete bind group layout storing entries in caller-declared order.
#[derive(Clone, Debug)]
pub struct Dx12BindGroupLayout {
    pub label: Option<String>,
    pub entries: Vec<types::BindGroupLayoutEntry>,
}

impl Dx12BindGroupLayout {
    pub fn new(label: types::Label<'_>, entries: &[types::BindGroupLayoutEntry]) -> Self {
        Self {
            label: label.map(str::to_owned),
            entries: entries.to_vec(),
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

/// Resource bound to a bind group entry.
pub enum Dx12BindingResource<'a> {
    Buffer(Dx12BufferBinding<'a>),
    TextureView(&'a Dx12TextureView),
    Sampler(&'a Dx12Sampler),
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

/// Dynamic uniform root-descriptor binding recorded inside a [`Dx12BindGroup`].
#[derive(Clone)]
pub(crate) struct DynamicUniformBinding {
    pub base_gpu_va: u64,
    pub _buffer: Dx12Buffer,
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
            self.heaps.general.free(handle);
        }
    }
}

/// Concrete zero-vtable DX12 bind group.
#[derive(Clone)]
pub struct Dx12BindGroup {
    pub(crate) view_table: Option<DualHandle>,
    pub(crate) dynamic_uniforms: Arc<[DynamicUniformBinding]>,
    pub(crate) buffers_to_bind: Arc<[(Dx12Buffer, D3D12_RESOURCE_STATES)]>,
    pub(crate) views_to_bind: Arc<[(Dx12TextureView, D3D12_RESOURCE_STATES)]>,
    _inner: Arc<Dx12BindGroupInner>,
}

impl Dx12BindGroup {
    pub(crate) fn new(
        device: &ID3D12Device,
        heaps: &Arc<DescriptorHeaps>,
        desc: &Dx12BindGroupDescriptor<'_>,
    ) -> Result<Self, Dx12Error> {
        let mut cpu_handles = Vec::new();
        let mut temp_cpu_allocs = Vec::new();
        let mut sampler_indices = Vec::new();
        let mut dynamic_uniforms = Vec::new();
        let mut keep_buffers = Vec::new();
        let mut keep_views = Vec::new();
        let mut keep_samplers = Vec::new();
        let mut buffers_to_bind = Vec::new();
        let mut views_to_bind = Vec::new();

        for layout_entry in &desc.layout.entries {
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
                (types::BindingType::Sampler(_), Dx12BindingResource::Sampler(s)) => {
                    sampler_indices.push(s.heap_index);
                    keep_samplers.push((*s).clone());
                }
                (
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        ..
                    },
                    Dx12BindingResource::Buffer(bb),
                ) => {
                    dynamic_uniforms.push(DynamicUniformBinding {
                        base_gpu_va: bb.buffer.gpu_va + bb.offset,
                        _buffer: bb.buffer.clone(),
                    });
                    buffers_to_bind.push((
                        bb.buffer.clone(),
                        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
                    ));
                    keep_buffers.push(bb.buffer.clone());
                }
                (
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        ..
                    },
                    Dx12BindingResource::Buffer(bb),
                ) => {
                    let h = heaps.cbv_cpu.alloc(device)?;
                    let raw_size = bb.size.unwrap_or_else(|| bb.buffer.size.saturating_sub(bb.offset));
                    let aligned = ((raw_size + 255) & !255).max(256) as u32;
                    let cbv = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                        BufferLocation: bb.buffer.gpu_va + bb.offset,
                        SizeInBytes: aligned,
                    };
                    // SAFETY: `cbv` describes a valid 256-byte-aligned slice of `bb.buffer`.
                    unsafe { device.CreateConstantBufferView(Some(&cbv), h.raw) };
                    cpu_handles.push(h.raw);
                    temp_cpu_allocs.push(h);
                    buffers_to_bind.push((
                        bb.buffer.clone(),
                        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
                    ));
                    keep_buffers.push(bb.buffer.clone());
                }
                (
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Storage { read_only: true },
                        ..
                    },
                    Dx12BindingResource::Buffer(bb),
                ) => {
                    let h = heaps.cbv_cpu.alloc(device)?;
                    let raw_size = bb.size.unwrap_or_else(|| bb.buffer.size.saturating_sub(bb.offset));
                    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_SRV {
                                FirstElement: bb.offset / 4,
                                NumElements: (raw_size / 4).max(1) as u32,
                                StructureByteStride: 0,
                                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            },
                        },
                    };
                    // SAFETY: valid raw buffer SRV into live `bb.buffer`.
                    unsafe { device.CreateShaderResourceView(&bb.buffer.resource, Some(&srv), h.raw) };
                    cpu_handles.push(h.raw);
                    temp_cpu_allocs.push(h);
                    buffers_to_bind.push((
                        bb.buffer.clone(),
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                    ));
                    keep_buffers.push(bb.buffer.clone());
                }
                (
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Storage { read_only: false },
                        ..
                    },
                    Dx12BindingResource::Buffer(bb),
                ) => {
                    let h = heaps.cbv_cpu.alloc(device)?;
                    let raw_size = bb.size.unwrap_or_else(|| bb.buffer.size.saturating_sub(bb.offset));
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                FirstElement: bb.offset / 4,
                                NumElements: (raw_size / 4).max(1) as u32,
                                StructureByteStride: 0,
                                CounterOffsetInBytes: 0,
                                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            },
                        },
                    };
                    // SAFETY: valid raw buffer UAV into live `bb.buffer`.
                    unsafe {
                        device.CreateUnorderedAccessView(&bb.buffer.resource, None, Some(&uav), h.raw)
                    };
                    cpu_handles.push(h.raw);
                    temp_cpu_allocs.push(h);
                    buffers_to_bind.push((bb.buffer.clone(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
                    keep_buffers.push(bb.buffer.clone());
                }
                (types::BindingType::Texture { .. }, Dx12BindingResource::TextureView(tv)) => {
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
                (types::BindingType::StorageTexture { .. }, Dx12BindingResource::TextureView(tv)) => {
                    let uav = tv.uav().ok_or_else(|| {
                        Dx12Error::InvalidArgument("texture view lacks STORAGE_BINDING UAV".into())
                    })?;
                    cpu_handles.push(uav);
                    views_to_bind.push(((*tv).clone(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
                    keep_views.push((*tv).clone());
                }
                _ => {
                    for h in temp_cpu_allocs {
                        heaps.cbv_cpu.free(h);
                    }
                    return Err(Dx12Error::InvalidArgument(format!(
                        "mismatched resource type at binding {}",
                        layout_entry.binding
                    )));
                }
            }
        }

        // Trailing sampler-index SRV matching Naga HLSL `nagaGroup{N}SamplerIndexArray`.
        let sampler_index_buffer = if !sampler_indices.is_empty() {
            let sib = heaps.sampler_index_cache.get_or_create(device, &sampler_indices)?;
            let h = heaps.cbv_cpu.alloc(device)?;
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
            unsafe { device.CreateShaderResourceView(&sib.resource, Some(&srv), h.raw) };
            cpu_handles.push(h.raw);
            temp_cpu_allocs.push(h);
            Some(sib)
        } else {
            None
        };

        let view_table = if !cpu_handles.is_empty() {
            Some(heaps.upload_view_table(device, &cpu_handles)?)
        } else {
            None
        };
        for h in temp_cpu_allocs {
            heaps.cbv_cpu.free(h);
        }

        Ok(Self {
            view_table,
            dynamic_uniforms: dynamic_uniforms.into(),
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

/// Descriptor for creating a [`Dx12PipelineLayout`].
pub struct Dx12PipelineLayoutDescriptor<'a> {
    pub label: types::Label<'a>,
    pub bind_group_layouts: &'a [Option<&'a Dx12BindGroupLayout>],
    pub immediate_size: u32,
}

/// Root-parameter indices assigned to a single bind group inside a [`Dx12PipelineLayout`].
#[derive(Clone, Copy, Debug)]
pub struct BindGroupRootInfo {
    pub view_table_root_index: Option<u32>,
    pub dynamic_uniform_base_root: u32,
    pub dynamic_uniform_count: u32,
    pub dynamic_storage_offsets_root: Option<(u32, u32)>,
}

/// Concrete D3D12 root signature implementing the exact register-cursor ABI of Rune's `.dxbc`
/// shaders (`D3D_ROOT_SIGNATURE_VERSION_1_0` + `ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT`).
#[derive(Clone)]
pub struct Dx12PipelineLayout {
    pub raw: ID3D12RootSignature,
    pub immediates_root: Option<(u32, u32)>,
    pub bind_groups: [Option<BindGroupRootInfo>; MAX_BIND_GROUPS],
    pub sampler_heap_root: Option<u32>,
    pub special_constants_root: u32,
    pub bindings: RootSignatureBindings,
}

fn map_range_type(ty: &types::BindingType) -> Option<D3D12_DESCRIPTOR_RANGE_TYPE> {
    match ty {
        types::BindingType::Sampler(_) => None,
        types::BindingType::Buffer {
            ty: types::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            ..
        } => None,
        types::BindingType::Buffer {
            ty: types::BufferBindingType::Uniform,
            ..
        } => Some(D3D12_DESCRIPTOR_RANGE_TYPE_CBV),
        types::BindingType::Buffer {
            ty: types::BufferBindingType::Storage { read_only: true },
            ..
        }
        | types::BindingType::Texture { .. }
        | types::BindingType::AccelerationStructure { .. } => Some(D3D12_DESCRIPTOR_RANGE_TYPE_SRV),
        types::BindingType::Buffer {
            ty: types::BufferBindingType::Storage { read_only: false },
            ..
        }
        | types::BindingType::StorageTexture { .. } => Some(D3D12_DESCRIPTOR_RANGE_TYPE_UAV),
        types::BindingType::ExternalTexture => None,
    }
}

impl Dx12PipelineLayout {
    pub(crate) fn new(
        device: &ID3D12Device,
        lib: &D3d12Lib,
        desc: &Dx12PipelineLayoutDescriptor<'_>,
    ) -> Result<Self, Dx12Error> {
        let mut cbv = (0u32, 0u32); // (space, register)
        let mut srv = (0u32, 0u32);
        let mut uav = (0u32, 0u32);
        let mut parameters: Vec<D3D12_ROOT_PARAMETER> = Vec::new();
        let mut bindings = RootSignatureBindings::default();

        // 1. Immediates at (b0, space0) -> advances bind_cbv to (space 1, register 1)!
        let immediates_root = if desc.immediate_size > 0 {
            let root_idx = parameters.len() as u32;
            let dwords = desc.immediate_size / 4;
            parameters.push(D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: cbv.1,
                        RegisterSpace: cbv.0,
                        Num32BitValues: dwords,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            });
            bindings.immediates = Some((cbv.0, cbv.1, dwords));
            cbv.1 += 1;
            cbv.0 += 1;
            Some((root_idx, dwords))
        } else {
            None
        };

        // Pre-count descriptor ranges so `ranges` NEVER reallocates while pointers reference it.
        let mut total_ranges = 0usize;
        let mut sampler_in_any_group = false;
        for bgl in desc.bind_group_layouts.iter().flatten() {
            let mut has_sampler = false;
            for entry in &bgl.entries {
                match entry.ty {
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        ..
                    } => {}
                    types::BindingType::Sampler(_) => has_sampler = true,
                    types::BindingType::ExternalTexture => total_ranges += 4,
                    _ => total_ranges += 1,
                }
            }
            if has_sampler {
                total_ranges += 1; // trailing sampler-index SRV
                sampler_in_any_group = true;
            }
        }
        if sampler_in_any_group {
            total_ranges += 2; // global s0..s2047 + s2048..s4095
        }
        let mut ranges: Vec<D3D12_DESCRIPTOR_RANGE> = Vec::with_capacity(total_ranges);
        let mut bind_groups = [None; MAX_BIND_GROUPS];

        // 2. Bind groups 0..4 in exact wgpu/Naga HLSL register-cursor order.
        for (group_idx, opt_bgl) in desc.bind_group_layouts.iter().enumerate().take(MAX_BIND_GROUPS)
        {
            let Some(bgl) = opt_bgl else {
                continue;
            };
            let mut vis_static = types::ShaderStages::empty();
            let mut vis_dyn_ubo = types::ShaderStages::empty();
            let mut vis_dyn_storage = types::ShaderStages::empty();
            let mut sampler_count = 0u32;
            let mut dyn_storage_count = 0u32;

            for entry in &bgl.entries {
                match entry.ty {
                    types::BindingType::Sampler(_) => {
                        vis_static |= types::ShaderStages::all();
                        sampler_count += 1;
                    }
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        ..
                    } => vis_dyn_ubo |= entry.visibility,
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Storage { .. },
                        has_dynamic_offset: true,
                        ..
                    } => {
                        vis_dyn_storage |= entry.visibility;
                        vis_static |= entry.visibility;
                    }
                    _ => vis_static |= entry.visibility,
                }
            }

            let range_base = ranges.len();
            for entry in &bgl.entries {
                let count = entry.count.map_or(1, NonZeroU32::get);
                if matches!(entry.ty, types::BindingType::ExternalTexture) {
                    for _ in 0..3 {
                        ranges.push(D3D12_DESCRIPTOR_RANGE {
                            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                            NumDescriptors: count,
                            BaseShaderRegister: srv.1,
                            RegisterSpace: srv.0,
                            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                        });
                        srv.1 += count;
                    }
                    ranges.push(D3D12_DESCRIPTOR_RANGE {
                        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
                        NumDescriptors: count,
                        BaseShaderRegister: cbv.1,
                        RegisterSpace: cbv.0,
                        OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                    });
                    cbv.1 += count;
                    continue;
                }
                let Some(range_ty) = map_range_type(&entry.ty) else {
                    continue;
                };
                if matches!(
                    entry.ty,
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Storage { .. },
                        has_dynamic_offset: true,
                        ..
                    }
                ) {
                    dyn_storage_count += 1;
                }
                let cursor = match range_ty {
                    D3D12_DESCRIPTOR_RANGE_TYPE_CBV => &mut cbv,
                    D3D12_DESCRIPTOR_RANGE_TYPE_SRV => &mut srv,
                    D3D12_DESCRIPTOR_RANGE_TYPE_UAV => &mut uav,
                    _ => unreachable!(),
                };
                bindings
                    .resource_map
                    .push(((group_idx as u32, entry.binding), *cursor));
                ranges.push(D3D12_DESCRIPTOR_RANGE {
                    RangeType: range_ty,
                    NumDescriptors: count,
                    BaseShaderRegister: cursor.1,
                    RegisterSpace: cursor.0,
                    OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                });
                cursor.1 += count;
            }

            if sampler_count > 0 {
                bindings.sampler_index_buffers.push((group_idx as u32, srv));
                ranges.push(D3D12_DESCRIPTOR_RANGE {
                    RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                    NumDescriptors: 1,
                    BaseShaderRegister: srv.1,
                    RegisterSpace: srv.0,
                    OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                });
                srv.1 += 1;
            }

            let view_table_root_index = if ranges.len() > range_base {
                let idx = parameters.len() as u32;
                let slice = &ranges[range_base..];
                parameters.push(D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                            NumDescriptorRanges: slice.len() as u32,
                            pDescriptorRanges: slice.as_ptr(),
                        },
                    },
                    ShaderVisibility: map_shader_visibility(vis_static),
                });
                Some(idx)
            } else {
                None
            };

            let dynamic_uniform_base_root = parameters.len() as u32;
            let mut dynamic_uniform_count = 0u32;
            let dyn_ubo_vis = map_shader_visibility(vis_dyn_ubo);
            for entry in &bgl.entries {
                if !matches!(
                    entry.ty,
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        ..
                    }
                ) {
                    continue;
                }
                bindings
                    .resource_map
                    .push(((group_idx as u32, entry.binding), cbv));
                parameters.push(D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR {
                            ShaderRegister: cbv.1,
                            RegisterSpace: cbv.0,
                        },
                    },
                    ShaderVisibility: dyn_ubo_vis,
                });
                cbv.1 += entry.count.map_or(1, NonZeroU32::get);
                dynamic_uniform_count += 1;
            }

            let dynamic_storage_offsets_root = if dyn_storage_count > 0 {
                let idx = parameters.len() as u32;
                parameters.push(D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: cbv.1,
                            RegisterSpace: cbv.0,
                            Num32BitValues: dyn_storage_count,
                        },
                    },
                    ShaderVisibility: map_shader_visibility(vis_dyn_storage),
                });
                cbv.1 += 1;
                Some((idx, dyn_storage_count))
            } else {
                None
            };

            bind_groups[group_idx] = Some(BindGroupRootInfo {
                view_table_root_index,
                dynamic_uniform_base_root,
                dynamic_uniform_count,
                dynamic_storage_offsets_root,
            });
        }

        // 3. Global 2048+2048 sampler descriptor table (s0..s2047 & s2048..s4095, both offset 0).
        let sampler_heap_root = if sampler_in_any_group {
            let base = ranges.len();
            ranges.push(D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
                NumDescriptors: 2048,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            });
            ranges.push(D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
                NumDescriptors: 2048,
                BaseShaderRegister: 2048,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            });
            let idx = parameters.len() as u32;
            let slice = &ranges[base..];
            parameters.push(D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: slice.len() as u32,
                        pDescriptorRanges: slice.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            });
            Some(idx)
        } else {
            None
        };
        debug_assert_eq!(ranges.len(), total_ranges);

        // 4. 3-dword SpecialConstants (`first_vertex`, `first_instance`, `num_workgroups`).
        let special_constants_root = parameters.len() as u32;
        parameters.push(D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: cbv.1,
                    RegisterSpace: cbv.0,
                    Num32BitValues: 3,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
        bindings.special_constants = Some(cbv);

        let root_desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: parameters.len() as u32,
            pParameters: if parameters.is_empty() {
                ptr::null()
            } else {
                parameters.as_ptr()
            },
            NumStaticSamplers: 0,
            pStaticSamplers: ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        let blob = lib.serialize_root_signature(&root_desc)?;
        // SAFETY: `blob` is a freshly serialized valid D3D12 v1.0 root signature.
        let raw: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &blob) }
            .map_err(|e| Dx12Error::from_win("CreateRootSignature", &e))?;
        set_debug_name(&raw, desc.label);

        Ok(Self {
            raw,
            immediates_root,
            bind_groups,
            sampler_heap_root,
            special_constants_root,
            bindings,
        })
    }
}
