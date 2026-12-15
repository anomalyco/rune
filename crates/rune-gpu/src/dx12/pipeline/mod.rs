//! Deterministic D3D12 Root Signature matching ALL precompiled Rune `.dxbc` shaders and
//! pipeline/bind-group types.

#![allow(unsafe_code)]

mod bind_group;
mod pso;

pub(crate) use bind_group::DynamicBufferEntry;
pub use bind_group::{
    Dx12BindGroup, Dx12BindGroupDescriptor, Dx12BindGroupEntry, Dx12BindGroupLayout,
    Dx12BindingResource, Dx12BufferBinding,
};
pub use pso::{
    DX12_PSO_LOCK, Dx12ComputePipeline, Dx12ComputePipelineDescriptor, Dx12FragmentState,
    Dx12RenderPipeline, Dx12RenderPipelineDescriptor, Dx12VertexState,
};

use std::num::NonZeroU32;
use std::ptr;
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::dx12::device::{CommandSignatures, D3d12Lib};
use crate::dx12::shader::RootSignatureBindings;
use crate::dx12::{Dx12Error, map_shader_visibility, set_debug_name};
use crate::types;

/// Maximum bind groups supported by Rune's D3D12 root signature ABI.
pub const MAX_BIND_GROUPS: usize = 4;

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
    indirect_sigs: Arc<OnceLock<CommandSignatures>>,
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
        let mut cbv = (0u32, 0u32);
        let mut srv = (0u32, 0u32);
        let mut uav = (0u32, 0u32);
        let mut parameters: Vec<D3D12_ROOT_PARAMETER> = Vec::new();
        let mut bindings = RootSignatureBindings::default();

        // 1. Immediates at (b0, space0) -> advances bind_cbv to (space 1, register 1).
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
                total_ranges += 1;
                sampler_in_any_group = true;
            }
        }
        if sampler_in_any_group {
            total_ranges += 2;
        }
        let mut ranges: Vec<D3D12_DESCRIPTOR_RANGE> = Vec::with_capacity(total_ranges);
        let mut bind_groups = [None; MAX_BIND_GROUPS];

        // 2. Bind groups 0..4 in exact wgpu/Naga HLSL register-cursor order.
        for (group_idx, opt_bgl) in desc.bind_group_layouts.iter().enumerate().take(MAX_BIND_GROUPS)
        {
            let Some(bgl) = opt_bgl else { continue };
            let mut vis_static = types::ShaderStages::empty();
            let mut vis_dyn_ubo = types::ShaderStages::empty();
            let mut vis_dyn_storage = types::ShaderStages::empty();
            let mut sampler_count = 0u32;
            let mut dyn_storage_count = 0u32;

            for entry in &bgl.entries {
                match entry.ty {
                    types::BindingType::Sampler(_) => {
                        vis_static |= types::ShaderStages::all();
                        sampler_count += entry.count.map_or(1, NonZeroU32::get);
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
                let Some(range_ty) = map_range_type(&entry.ty) else { continue };
                if matches!(
                    entry.ty,
                    types::BindingType::Buffer {
                        ty: types::BufferBindingType::Storage { .. },
                        has_dynamic_offset: true,
                        ..
                    }
                ) {
                    dyn_storage_count += count;
                }
                let cursor = match range_ty {
                    D3D12_DESCRIPTOR_RANGE_TYPE_CBV => &mut cbv,
                    D3D12_DESCRIPTOR_RANGE_TYPE_SRV => &mut srv,
                    D3D12_DESCRIPTOR_RANGE_TYPE_UAV => &mut uav,
                    _ => unreachable!(),
                };
                bindings.resource_map.push(((group_idx as u32, entry.binding), *cursor));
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
                let count = entry.count.map_or(1, NonZeroU32::get);
                bindings.resource_map.push(((group_idx as u32, entry.binding), cbv));
                for _ in 0..count {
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
                    cbv.1 += 1;
                    dynamic_uniform_count += 1;
                }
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

        // 3. Global 2048+2048 sampler descriptor table (s0..s2047 & s2048..s4095).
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
            pParameters: if parameters.is_empty() { ptr::null() } else { parameters.as_ptr() },
            NumStaticSamplers: 0,
            pStaticSamplers: ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        // SAFETY: `parameters` and pre-sized `ranges` outlive `serialize_root_signature`.
        let blob = unsafe { lib.serialize_root_signature(&root_desc)? };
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
            indirect_sigs: Arc::new(OnceLock::new()),
        })
    }

    /// Lazily constructs indirect command signatures that also populate this layout's 3-dword
    /// `SpecialConstants` root parameter (`D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT` + draw/dispatch).
    pub(crate) fn indirect_command_signatures_with_specials(
        &self,
        device: &ID3D12Device,
    ) -> Result<&CommandSignatures, Dx12Error> {
        if let Some(sigs) = self.indirect_sigs.get() {
            return Ok(sigs);
        }
        let built = CommandSignatures::create_with_special_constants(
            device,
            &self.raw,
            self.special_constants_root,
        )?;
        drop(self.indirect_sigs.set(built));
        Ok(self.indirect_sigs.get().expect("initialized above"))
    }
}