//! Layouts derived from a pipeline's shaders, for a pipeline made with `layout: None`, as
//! wgpu-core derives them: each group holds every resource the pipeline's entry points use,
//! visible to the stages that use it and typed by its declaration, and the immediates are as
//! large as the largest a stage uses. `get_bind_group_layout` hands out its groups. A module
//! that failed to parse or an entry point it doesn't have is an `Err`, which the caller reports
//! to the error scope as an explicit layout's failure would be, rather than a panic.

#[cfg(feature = "metal-wgsl-compiler")]
use std::collections::BTreeMap;
#[cfg(feature = "metal-wgsl-compiler")]
use std::num::NonZeroU32;
use std::sync::Arc;

#[cfg(feature = "metal-wgsl-compiler")]
use wgpu::naga;

use super::layout::LayoutRaw;
#[cfg(feature = "metal-wgsl-compiler")]
use super::layout::{BindGroupLayout, PipelineLayout};
use super::shader::{ShaderStage, WgslCompilerHooks, missing_wgsl_compiler_error, wgsl_compiler_hooks};
#[cfg(feature = "metal-wgsl-compiler")]
use super::shader::ShaderModule;

/// An entry point a layout is derived from.
#[cfg_attr(not(feature = "metal-wgsl-compiler"), allow(dead_code))]
pub(super) struct Use<'a> {
    pub(super) module: &'a wgpu::ShaderModule,
    pub(super) entry: Option<&'a str>,
    pub(super) kind: ShaderStage,
}

pub(super) fn layout(
    uses: &[Use<'_>],
    device_features: wgpu::Features,
    device_limits: crate::binding_array::BindingArrayLimits,
    ray_query_limits: crate::ray_query::RayQueryLimits,
) -> Result<Arc<LayoutRaw>, String> {
    layout_with_hooks(uses, device_features, device_limits, ray_query_limits, wgsl_compiler_hooks())
}

pub(super) fn layout_with_hooks(
    uses: &[Use<'_>],
    device_features: wgpu::Features,
    device_limits: crate::binding_array::BindingArrayLimits,
    ray_query_limits: crate::ray_query::RayQueryLimits,
    hooks: Option<&WgslCompilerHooks>,
) -> Result<Arc<LayoutRaw>, String> {
    let Some(hooks) = hooks else {
        return Err(missing_wgsl_compiler_error("derived pipeline layout"));
    };
    (hooks.derive_layout)(uses, device_features, device_limits, ray_query_limits)
}

#[cfg(feature = "metal-wgsl-compiler")]
pub(super) fn derive_layout_naga(
    uses: &[Use<'_>],
    device_features: wgpu::Features,
    device_limits: crate::binding_array::BindingArrayLimits,
    ray_query_limits: crate::ray_query::RayQueryLimits,
) -> Result<Arc<LayoutRaw>, String> {
    let mut groups: BTreeMap<u32, BTreeMap<u32, wgpu::BindGroupLayoutEntry>> = BTreeMap::new();
    let mut immediates = 0;
    for point in uses {
        let Some(ShaderModule::Naga(ir)) = point.module.as_custom::<ShaderModule>() else {
            return Err(super::unsupported_message(format_args!(
                "a layout derived from a precompiled library's entry points"
            )));
        };
        let parsed = ir.try_parsed()?;
        let super::wgsl_compiler::NagaParsed { module, info } =
            super::wgsl_compiler::parsed_module(parsed)?;
        let index = entry(module, point)?;
        let used = info.get_entry_point(index);
        let visibility = match point.kind {
            ShaderStage::Vertex => wgpu::ShaderStages::VERTEX,
            ShaderStage::Fragment => wgpu::ShaderStages::FRAGMENT,
            ShaderStage::Compute => wgpu::ShaderStages::COMPUTE,
        };
        for (handle, var) in module.global_variables.iter() {
            if used[handle].is_empty() { continue }
            if var.space == naga::AddressSpace::Immediate {
                immediates = immediates.max(module.types[var.ty].inner.size(module.to_ctx()));
                continue;
            }
            let Some(binding) = var.binding else { continue };
            if binding.group >= 8 {
                return Err(derive_err(format_args!("bind group {} exceeds maximum (8)", binding.group)));
            }
            let (ty, count) = binding_type(module, var, device_features)?;
            match groups.entry(binding.group).or_default().entry(binding.binding) {
                std::collections::btree_map::Entry::Occupied(mut existing) => {
                    if existing.get().ty != ty || existing.get().count != count {
                        return Err(derive_err(format_args!(
                            "@group({}) @binding({}) has conflicting types/counts ({:?}, {:?}) and ({:?}, {:?})",
                            binding.group,
                            binding.binding,
                            existing.get().ty,
                            existing.get().count,
                            ty,
                            count,
                        )));
                    }
                    existing.get_mut().visibility |= visibility;
                }
                std::collections::btree_map::Entry::Vacant(vacant) => {
                    vacant.insert(wgpu::BindGroupLayoutEntry {
                        binding: binding.binding,
                        visibility,
                        ty,
                        count,
                    });
                }
            }
        }
    }
    let count = groups.keys().next_back().map_or(0, |&g| g + 1);
    let mut group_entries: Vec<Vec<wgpu::BindGroupLayoutEntry>> = Vec::with_capacity(count as usize);
    for g in 0..count {
        let entries: Vec<_> = groups.get(&g).map(|m| m.values().copied().collect()).unwrap_or_default();
        crate::binding_array::validate_layout_entries(
            &entries,
            device_features,
            device_limits,
            "derived pipeline layout",
        )?;
        group_entries.push(entries);
    }
    crate::binding_array::validate_pipeline_layout_entries(
        group_entries.iter().map(Vec::as_slice),
        device_limits,
        "derived pipeline layout",
    )?;
    crate::ray_query::validate_pipeline_layout_as_counts(
        group_entries.iter().map(Vec::as_slice),
        ray_query_limits,
        "derived pipeline layout",
    )?;
    let layouts: Vec<BindGroupLayout> = group_entries
        .iter()
        .map(|entries| BindGroupLayout::from_entries_unchecked(entries))
        .collect();
    let refs: Vec<_> = layouts.iter().map(Some).collect();
    PipelineLayout::try_from_groups(&refs, immediates).map(|p| p.raw)
}

/// Formats a layout derivation failure out of line: only a rejected pipeline pays for it.
#[cfg(feature = "metal-wgsl-compiler")]
#[cold]
#[inline(never)]
fn derive_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// The index of `point`'s entry point: the named one, or the module's only one of its kind.
#[cfg(feature = "metal-wgsl-compiler")]
fn entry(module: &naga::Module, point: &Use<'_>) -> Result<usize, String> {
    let kind = super::wgsl_compiler::to_naga_stage(point.kind);
    let mut of_kind = module.entry_points.iter().enumerate().filter(|(_, e)| e.stage == kind);
    match point.entry {
        Some(name) => of_kind.find(|(_, e)| e.name == name).map(|(i, _)| i).ok_or_else(|| derive_err(format_args!("no entry point {name}"))),
        None => match (of_kind.next(), of_kind.next()) {
            (Some((i, _)), None) => Ok(i),
            _ => Err(derive_err(format_args!("no single {:?} entry point", point.kind))),
        },
    }
}

/// The binding type and optional array count `var`'s declaration implies, or a validation error
/// if unsupported, unbounded, or missing a device feature.
#[cfg(feature = "metal-wgsl-compiler")]
fn binding_type(
    module: &naga::Module,
    var: &naga::GlobalVariable,
    device_features: wgpu::Features,
) -> Result<(wgpu::BindingType, Option<NonZeroU32>), String> {
    let (ty_handle, count) = match module.types[var.ty].inner {
        naga::TypeInner::BindingArray { base, size } => {
            let count = match size {
                naga::ArraySize::Constant(n) => n,
                naga::ArraySize::Dynamic => {
                    return Err(
                        "cannot derive pipeline layout for unbounded binding_array; supply an explicit PipelineLayout".into(),
                    );
                }
                naga::ArraySize::Pending(_) => {
                    return Err(
                        "cannot derive pipeline layout for override-sized binding_array; supply an explicit PipelineLayout".into(),
                    );
                }
            };
            (base, Some(count))
        }
        _ => (var.ty, None),
    };
    let buffer = |ty| Ok((wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None }, count));
    match var.space {
        naga::AddressSpace::Uniform => return buffer(wgpu::BufferBindingType::Uniform),
        naga::AddressSpace::Storage { access } => {
            return buffer(wgpu::BufferBindingType::Storage { read_only: !access.contains(naga::StorageAccess::STORE) });
        }
        _ => {}
    }
    let ty = match module.types[ty_handle].inner {
        naga::TypeInner::Sampler { comparison } => wgpu::BindingType::Sampler(if comparison {
            wgpu::SamplerBindingType::Comparison
        } else {
            wgpu::SamplerBindingType::Filtering
        }),
        naga::TypeInner::Image { dim, arrayed, class } => {
            let view_dimension = match dim {
                naga::ImageDimension::D1 => wgpu::TextureViewDimension::D1,
                naga::ImageDimension::D2 if arrayed => wgpu::TextureViewDimension::D2Array,
                naga::ImageDimension::D2 => wgpu::TextureViewDimension::D2,
                naga::ImageDimension::D3 => wgpu::TextureViewDimension::D3,
                naga::ImageDimension::Cube if arrayed => wgpu::TextureViewDimension::CubeArray,
                naga::ImageDimension::Cube => wgpu::TextureViewDimension::Cube,
            };
            match class {
                naga::ImageClass::Sampled { kind, multi } => wgpu::BindingType::Texture {
                    sample_type: match kind {
                        naga::ScalarKind::Sint => wgpu::TextureSampleType::Sint,
                        naga::ScalarKind::Uint => wgpu::TextureSampleType::Uint,
                        _ => wgpu::TextureSampleType::Float { filterable: true },
                    },
                    view_dimension,
                    multisampled: multi,
                },
                naga::ImageClass::Depth { multi } => {
                    wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension, multisampled: multi }
                }
                naga::ImageClass::Storage { format, access } => wgpu::BindingType::StorageTexture {
                    access: if access.contains(naga::StorageAccess::ATOMIC) {
                        wgpu::StorageTextureAccess::Atomic
                    } else if access.contains(naga::StorageAccess::LOAD | naga::StorageAccess::STORE) {
                        wgpu::StorageTextureAccess::ReadWrite
                    } else if access.contains(naga::StorageAccess::STORE) {
                        wgpu::StorageTextureAccess::WriteOnly
                    } else {
                        wgpu::StorageTextureAccess::ReadOnly
                    },
                    format: wgpu_naga_bridge::map_storage_format_from_naga(format),
                    view_dimension,
                },
                naga::ImageClass::External => {
                    crate::external_texture::require_feature(device_features, "derived pipeline layout")?;
                    wgpu::BindingType::ExternalTexture
                }
            }
        }
        naga::TypeInner::AccelerationStructure { vertex_return } => {
            crate::ray_query::require_binding_features(device_features, vertex_return, "derived pipeline layout")?;
            wgpu::BindingType::AccelerationStructure { vertex_return }
        }
        ref other => return Err(super::unsupported_message(format_args!("a binding of type {other:?}"))),
    };
    Ok((ty, count))
}