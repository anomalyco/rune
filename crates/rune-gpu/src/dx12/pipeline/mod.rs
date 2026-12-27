//! Deterministic D3D12 Root Signature matching ALL precompiled Rune `.dxbc` shaders and
//! pipeline/bind-group types.

#![allow(unsafe_code)]

mod bind_group;
mod cache;
mod pso;
mod pso_lock;
#[cfg(test)]
mod tests;

pub(crate) use bind_group::DynamicBufferEntry;
pub use bind_group::{
    Dx12BindGroup, Dx12BindGroupDescriptor, Dx12BindGroupEntry, Dx12BindGroupLayout,
    Dx12BindingResource, Dx12BufferBinding,
};
pub use cache::{
    CacheHeaderError, DX12_PIPELINE_CACHE_FORMAT_VERSION, DX12_PIPELINE_CACHE_HEADER_LEN,
    DX12_PIPELINE_CACHE_MAGIC, Dx12PipelineCache, MAX_PIPELINE_CACHE_BYTES, PipelineCacheIdentity,
    decode_cache_blob, encode_cache_blob,
};
pub(crate) use pso::{
    Dx12ComputePipelineRef, Dx12FragmentStageRef, Dx12RenderPipelineRef, Dx12VertexStageRef,
};
pub use pso::{
    Dx12ComputePipeline, Dx12ComputePipelineDescriptor, Dx12FragmentState, Dx12RenderPipeline,
    Dx12RenderPipelineDescriptor, Dx12VertexState,
};
pub use pso_lock::DX12_PSO_LOCK;

use std::num::NonZeroU32;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rune_core::FxHashMap;

use crate::win_com::d3d12::*;

use crate::dx12::device::D3d12Lib;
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

pub(crate) const ROOT_SIG_PRUNE_THRESHOLD: usize = 32;
const ROOT_SIG_RETAIN_CAPACITY: usize = 16;
static NEXT_LAYOUT_ID: AtomicU64 = AtomicU64::new(1);

/// Canonical cache key covering every input read by [`Dx12PipelineLayout::new`].
///
/// Buffer `min_binding_size` is normalized to `None` because D3D12 root signatures and
/// [`RootSignatureBindings`] ignore it (each [`Dx12PipelineLayout`] retains the caller's exact
/// `group_layouts` for bind-group compatibility checks). Trailing `None` slots share a key, while
/// interior gaps and `Some(&[])` remain distinct from `None`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RootSigKey {
    pub(crate) immediate_size: u32,
    pub(crate) groups: [Option<Arc<[types::BindGroupLayoutEntry]>>; MAX_BIND_GROUPS],
}

impl RootSigKey {
    pub(crate) fn from_desc(desc: &Dx12PipelineLayoutDescriptor<'_>) -> Self {
        debug_assert!(desc.bind_group_layouts.len() <= MAX_BIND_GROUPS);
        let groups = core::array::from_fn(|i| {
            desc.bind_group_layouts
                .get(i)
                .copied()
                .flatten()
                .map(|bgl| normalize_entries(&bgl.entries))
        });
        Self { immediate_size: desc.immediate_size, groups }
    }
}

fn normalize_entries(
    entries: &Arc<[types::BindGroupLayoutEntry]>,
) -> Arc<[types::BindGroupLayoutEntry]> {
    let has_min_size = entries.iter().any(|entry| {
        matches!(entry.ty, types::BindingType::Buffer { min_binding_size: Some(_), .. })
    });
    if !has_min_size {
        return Arc::clone(entries);
    }
    entries
        .iter()
        .map(|entry| match entry.ty {
            types::BindingType::Buffer { ty, has_dynamic_offset, .. } => {
                types::BindGroupLayoutEntry {
                    ty: types::BindingType::Buffer {
                        ty,
                        has_dynamic_offset,
                        min_binding_size: None,
                    },
                    ..*entry
                }
            }
            _ => *entry,
        })
        .collect()
}

/// Shared D3D12 root-signature payload kept alive via `Arc` by live [`Dx12PipelineLayout`]s.
pub(crate) struct CachedRootSig {
    pub(crate) raw: ID3D12RootSignature,
    pub(crate) immediates_root: Option<(u32, u32)>,
    pub(crate) bind_groups: [Option<BindGroupRootInfo>; MAX_BIND_GROUPS],
    pub(crate) sampler_heap_root: Option<u32>,
    pub(crate) special_constants_root: u32,
    pub(crate) bindings: RootSignatureBindings,
    pub(crate) root_signature_hash: [u8; 32],
}

/// Per-device `Weak` cache deduplicating identical D3D12 root signatures.
///
/// Stores only `Weak` references (no strong COM handles), builds missing entries outside the
/// mutex, and drops any redundant entry from a concurrent race strictly outside the mutex.
pub(crate) struct RootSignatureCache<V = CachedRootSig> {
    entries: Mutex<FxHashMap<RootSigKey, Weak<V>>>,
}

impl<V> Default for RootSignatureCache<V> {
    fn default() -> Self {
        Self { entries: Mutex::new(FxHashMap::default()) }
    }
}

impl<V> RootSignatureCache<V> {
    pub(crate) fn get_or_try_insert<E>(
        &self,
        key: RootSigKey,
        build: impl FnOnce() -> Result<V, E>,
    ) -> Result<Arc<V>, E> {
        let hit = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .and_then(Weak::upgrade);
        if let Some(existing) = hit {
            return Ok(existing);
        }
        let built = Arc::new(build()?);
        let mut redundant = None;
        let chosen = {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
                redundant = Some(built);
                existing
            } else {
                if map.len() >= ROOT_SIG_PRUNE_THRESHOLD {
                    map.retain(|_, weak| weak.strong_count() > 0);
                }
                map.insert(key, Arc::downgrade(&built));
                built
            }
        };
        drop(redundant);
        Ok(chosen)
    }

    /// Prunes expired `Weak` entries and shrinks table capacity with hysteresis.
    pub(crate) fn trim_unused(&self) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, weak| weak.strong_count() > 0);
        let used = map.len();
        if used == 0 {
            map.shrink_to_fit();
        } else if map.capacity() > used.saturating_mul(4).max(ROOT_SIG_RETAIN_CAPACITY) {
            map.shrink_to(used.saturating_mul(2).max(ROOT_SIG_RETAIN_CAPACITY));
        }
    }

    #[cfg(test)]
    pub(crate) fn entry_count(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).capacity()
    }

    #[cfg(test)]
    pub(crate) fn is_unlocked(&self) -> bool {
        self.entries.try_lock().is_ok()
    }
}

/// Concrete D3D12 root signature implementing the exact register-cursor ABI of Rune's `.dxbc`
/// shaders (`D3D_ROOT_SIGNATURE_VERSION_1_0` + `ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT`).
#[derive(Clone)]
pub struct Dx12PipelineLayout {
    pub(crate) id: u64,
    pub raw: ID3D12RootSignature,
    pub immediates_root: Option<(u32, u32)>,
    pub bind_groups: [Option<BindGroupRootInfo>; MAX_BIND_GROUPS],
    pub(crate) group_layouts: [Option<Arc<[types::BindGroupLayoutEntry]>>; MAX_BIND_GROUPS],
    pub sampler_heap_root: Option<u32>,
    pub special_constants_root: u32,
    pub bindings: RootSignatureBindings,
    pub(crate) root_signature_hash: [u8; 32],
    _cached: Arc<CachedRootSig>,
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
        | types::BindingType::Texture { .. } => Some(D3D12_DESCRIPTOR_RANGE_TYPE_SRV),
        types::BindingType::Buffer {
            ty: types::BufferBindingType::Storage { read_only: false },
            ..
        }
        | types::BindingType::StorageTexture { .. } => Some(D3D12_DESCRIPTOR_RANGE_TYPE_UAV),
        types::BindingType::ExternalTexture => None,
    }
}

const MAX_ROOT_SIGNATURE_DWORDS: u32 = 64;
const SPECIAL_CONSTANTS_DWORDS: u32 = 3;

fn checked_advance(cursor: &mut u32, delta: u32, kind: &'static str) -> Result<u32, Dx12Error> {
    let base = *cursor;
    *cursor = base.checked_add(delta).ok_or_else(|| {
        Dx12Error::InvalidArgument(format!("pipeline layout {kind} register cursor overflow"))
    })?;
    Ok(base)
}

fn checked_root_signature_dwords(desc: &Dx12PipelineLayoutDescriptor<'_>) -> Result<u32, Dx12Error> {
    if desc.bind_group_layouts.len() > MAX_BIND_GROUPS {
        return Err(Dx12Error::InvalidArgument(format!(
            "pipeline layout has {} bind group layouts (maximum {MAX_BIND_GROUPS})",
            desc.bind_group_layouts.len()
        )));
    }
    if desc.immediate_size % types::IMMEDIATE_DATA_ALIGNMENT != 0 {
        return Err(Dx12Error::InvalidArgument(format!(
            "pipeline layout immediate_size {} must be a multiple of {}",
            desc.immediate_size,
            types::IMMEDIATE_DATA_ALIGNMENT
        )));
    }
    let overflow = || {
        Dx12Error::InvalidArgument(format!(
            "pipeline layout root signature cost exceeds {MAX_ROOT_SIGNATURE_DWORDS} DWORDs"
        ))
    };
    let mut cost = desc.immediate_size / types::IMMEDIATE_DATA_ALIGNMENT;
    let mut cbv_reg = u32::from(desc.immediate_size > 0);
    let mut srv_reg = 0u32;
    let mut uav_reg = 0u32;
    let mut sampler_in_any_group = false;
    for bgl in desc.bind_group_layouts.iter().flatten() {
        let mut has_view_table = false;
        let mut sampler_count = 0u32;
        let mut dyn_ubo_count = 0u32;
        let mut dyn_storage_count = 0u32;
        for entry in bgl.entries.iter() {
            let count = entry.count.map_or(1, NonZeroU32::get);
            match entry.ty {
                types::BindingType::Buffer {
                    ty: types::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    ..
                } => {
                    let cbv_cost = count.checked_mul(2).ok_or_else(overflow)?;
                    cost = cost.checked_add(cbv_cost).ok_or_else(overflow)?;
                    checked_advance(&mut dyn_ubo_count, count, "CBV")?;
                }
                types::BindingType::Buffer {
                    ty: types::BufferBindingType::Storage { .. },
                    has_dynamic_offset: true,
                    ..
                } => {
                    has_view_table = true;
                    dyn_storage_count = dyn_storage_count.checked_add(count).ok_or_else(overflow)?;
                }
                types::BindingType::Sampler(_) => {
                    has_view_table = true;
                    sampler_in_any_group = true;
                    checked_advance(&mut sampler_count, count, "sampler")?;
                }
                types::BindingType::ExternalTexture => {
                    has_view_table = true;
                    for _ in 0..3 {
                        checked_advance(&mut srv_reg, count, "SRV")?;
                    }
                    checked_advance(&mut cbv_reg, count, "CBV")?;
                }
                _ => has_view_table = true,
            }
            if let Some(range_ty) = map_range_type(&entry.ty) {
                match range_ty {
                    D3D12_DESCRIPTOR_RANGE_TYPE_CBV => checked_advance(&mut cbv_reg, count, "CBV")?,
                    D3D12_DESCRIPTOR_RANGE_TYPE_SRV => checked_advance(&mut srv_reg, count, "SRV")?,
                    D3D12_DESCRIPTOR_RANGE_TYPE_UAV => checked_advance(&mut uav_reg, count, "UAV")?,
                    _ => unreachable!(),
                };
            }
        }
        if sampler_count > 0 {
            checked_advance(&mut srv_reg, 1, "SRV")?;
        }
        checked_advance(&mut cbv_reg, dyn_ubo_count, "CBV")?;
        if dyn_storage_count > 0 {
            checked_advance(&mut cbv_reg, 1, "CBV")?;
        }
        if has_view_table {
            cost = cost.checked_add(1).ok_or_else(overflow)?;
        }
        cost = cost.checked_add(dyn_storage_count).ok_or_else(overflow)?;
    }
    if sampler_in_any_group {
        cost = cost.checked_add(1).ok_or_else(overflow)?;
    }
    cost = cost.checked_add(SPECIAL_CONSTANTS_DWORDS).ok_or_else(overflow)?;
    if cost > MAX_ROOT_SIGNATURE_DWORDS {
        return Err(Dx12Error::InvalidArgument(format!(
            "pipeline layout root signature cost {cost} exceeds {MAX_ROOT_SIGNATURE_DWORDS} DWORDs"
        )));
    }
    Ok(cost)
}

impl Dx12PipelineLayout {
    pub(crate) fn new(
        device: &ID3D12Device,
        lib: &D3d12Lib,
        cache: &RootSignatureCache,
        desc: &Dx12PipelineLayoutDescriptor<'_>,
    ) -> Result<Self, Dx12Error> {
        let validated_cost = checked_root_signature_dwords(desc)?;
        let key = RootSigKey::from_desc(desc);
        let group_layouts: [Option<Arc<[types::BindGroupLayoutEntry]>>; MAX_BIND_GROUPS] =
            core::array::from_fn(|i| {
                desc.bind_group_layouts
                    .get(i)
                    .copied()
                    .flatten()
                    .map(|bgl| Arc::clone(&bgl.entries))
            });
        let cached = cache
            .get_or_try_insert(key, || Self::build_cached(device, lib, desc, validated_cost))?;
        Ok(Self {
            id: NEXT_LAYOUT_ID.fetch_add(1, Ordering::Relaxed),
            raw: cached.raw.clone(),
            immediates_root: cached.immediates_root,
            bind_groups: cached.bind_groups,
            group_layouts,
            sampler_heap_root: cached.sampler_heap_root,
            special_constants_root: cached.special_constants_root,
            bindings: cached.bindings.clone(),
            root_signature_hash: cached.root_signature_hash,
            _cached: cached,
        })
    }

    fn build_cached(
        device: &ID3D12Device,
        lib: &D3d12Lib,
        desc: &Dx12PipelineLayoutDescriptor<'_>,
        validated_cost: u32,
    ) -> Result<CachedRootSig, Dx12Error> {
        let mut emitted_cost = 0u32;
        let mut cbv = (0u32, 0u32);
        let mut srv = (0u32, 0u32);
        let mut uav = (0u32, 0u32);
        let mut parameters: Vec<D3D12_ROOT_PARAMETER> = Vec::new();
        let mut bindings = RootSignatureBindings::default();

        // 1. Immediates at (b0, space0) -> advances bind_cbv to (space 1, register 1).
        let immediates_root = if desc.immediate_size > 0 {
            let root_idx = parameters.len() as u32;
            let dwords = desc.immediate_size / types::IMMEDIATE_DATA_ALIGNMENT;
            emitted_cost += dwords;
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
            for entry in bgl.entries.iter() {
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
        for (group_idx, opt_bgl) in desc.bind_group_layouts.iter().enumerate() {
            let Some(bgl) = opt_bgl else { continue };
            let mut vis_static = types::ShaderStages::empty();
            let mut vis_dyn_ubo = types::ShaderStages::empty();
            let mut vis_dyn_storage = types::ShaderStages::empty();
            let mut sampler_count = 0u32;
            let mut dyn_storage_count = 0u32;

            for entry in bgl.entries.iter() {
                match entry.ty {
                    types::BindingType::Sampler(_) => {
                        vis_static |= types::ShaderStages::all();
                        let ordinal = checked_advance(
                            &mut sampler_count,
                            entry.count.map_or(1, NonZeroU32::get),
                            "sampler",
                        )?;
                        bindings
                            .resource_map
                            .push(((group_idx as u32, entry.binding), (0, ordinal)));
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
            for entry in bgl.entries.iter() {
                let count = entry.count.map_or(1, NonZeroU32::get);
                if matches!(entry.ty, types::BindingType::ExternalTexture) {
                    for _ in 0..3 {
                        let base = checked_advance(&mut srv.1, count, "SRV")?;
                        ranges.push(D3D12_DESCRIPTOR_RANGE {
                            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                            NumDescriptors: count,
                            BaseShaderRegister: base,
                            RegisterSpace: srv.0,
                            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                        });
                    }
                    let base = checked_advance(&mut cbv.1, count, "CBV")?;
                    ranges.push(D3D12_DESCRIPTOR_RANGE {
                        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
                        NumDescriptors: count,
                        BaseShaderRegister: base,
                        RegisterSpace: cbv.0,
                        OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                    });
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
                let (cursor, kind) = match range_ty {
                    D3D12_DESCRIPTOR_RANGE_TYPE_CBV => (&mut cbv, "CBV"),
                    D3D12_DESCRIPTOR_RANGE_TYPE_SRV => (&mut srv, "SRV"),
                    D3D12_DESCRIPTOR_RANGE_TYPE_UAV => (&mut uav, "UAV"),
                    _ => unreachable!(),
                };
                let space = cursor.0;
                let base = checked_advance(&mut cursor.1, count, kind)?;
                bindings.resource_map.push(((group_idx as u32, entry.binding), (space, base)));
                ranges.push(D3D12_DESCRIPTOR_RANGE {
                    RangeType: range_ty,
                    NumDescriptors: count,
                    BaseShaderRegister: base,
                    RegisterSpace: space,
                    OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                });
            }

            if sampler_count > 0 {
                let base = checked_advance(&mut srv.1, 1, "SRV")?;
                bindings.sampler_index_buffers.push((group_idx as u32, (srv.0, base)));
                ranges.push(D3D12_DESCRIPTOR_RANGE {
                    RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                    NumDescriptors: 1,
                    BaseShaderRegister: base,
                    RegisterSpace: srv.0,
                    OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                });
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
                emitted_cost += 1;
                Some(idx)
            } else {
                None
            };

            let dynamic_uniform_base_root = parameters.len() as u32;
            let mut dynamic_uniform_count = 0u32;
            let dyn_ubo_vis = map_shader_visibility(vis_dyn_ubo);
            for entry in bgl.entries.iter() {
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
                    let reg = checked_advance(&mut cbv.1, 1, "CBV")?;
                    parameters.push(D3D12_ROOT_PARAMETER {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                        Anonymous: D3D12_ROOT_PARAMETER_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR {
                                ShaderRegister: reg,
                                RegisterSpace: cbv.0,
                            },
                        },
                        ShaderVisibility: dyn_ubo_vis,
                    });
                    dynamic_uniform_count += 1;
                    emitted_cost += 2;
                }
            }

            let dynamic_storage_offsets_root = if dyn_storage_count > 0 {
                let idx = parameters.len() as u32;
                let reg = checked_advance(&mut cbv.1, 1, "CBV")?;
                parameters.push(D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: reg,
                            RegisterSpace: cbv.0,
                            Num32BitValues: dyn_storage_count,
                        },
                    },
                    ShaderVisibility: map_shader_visibility(vis_dyn_storage),
                });
                emitted_cost += dyn_storage_count;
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
            emitted_cost += 1;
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
                    Num32BitValues: SPECIAL_CONSTANTS_DWORDS,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
        emitted_cost += SPECIAL_CONSTANTS_DWORDS;
        debug_assert_eq!(emitted_cost, validated_cost);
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
        let root_signature_hash = *rune_core::blake3::hash(&blob).as_bytes();
        // SAFETY: `blob` is a freshly serialized valid D3D12 v1.0 root signature.
        let raw: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &blob) }
            .map_err(|e| Dx12Error::from_win("CreateRootSignature", &e))?;
        set_debug_name(&raw, desc.label);

        Ok(CachedRootSig {
            raw,
            immediates_root,
            bind_groups,
            sampler_heap_root,
            special_constants_root,
            bindings,
            root_signature_hash,
        })
    }
}