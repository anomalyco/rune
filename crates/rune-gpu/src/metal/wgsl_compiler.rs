//! Runtime WGSL->MSL compiler backend for Rune's native Metal backend (`naga` + `MTLCompileOptions`).
//!
//! Gated behind `feature = "metal-wgsl-compiler"` and registered lazily into
//! [`super::shader::WGSL_COMPILER_HOOK`] via [`register`]. Built-in shaders hit
//! `builtin_native*.metallib` and never invoke this module; apps that never construct custom WGSL
//! shaders (`ElementShader`, `Compositor`, etc.) leave the hook unregistered so Thin LTO strips
//! `naga` from the linked binary.

use std::collections::BTreeMap;

use objc2_foundation::NSString;
use objc2_metal::{MTLCompileOptions, MTLDevice};
use naga::{
    back::{msl, pipeline_constants::process_overrides},
    proc::{BoundsCheckPolicies, BoundsCheckPolicy},
    valid::{Capabilities, ValidationFlags, Validator},
};

use super::Shared;
use super::layout::LayoutRaw;
use super::shader::{
    BindExternalTextureTarget, BindSamplerTarget, CompileError, Compiled,
    EntryPointResources, Ir, Msl, ParsedIr, Point, ResourceBinding, ShaderStage, WgslCompilerHooks,
    function, register_wgsl_compiler_hooks, wgsl_compiler_hooks,
};

pub(super) struct NagaParsed {
    pub(super) module: naga::Module,
    pub(super) info: naga::valid::ModuleInfo,
}

pub(super) fn parsed_module(parsed: &ParsedIr) -> Result<&NagaParsed, String> {
    parsed
        .downcast_ref::<NagaParsed>()
        .ok_or_else(|| "unexpected Metal shader IR representation".to_owned())
}

pub(super) fn to_naga_stage(kind: ShaderStage) -> naga::ShaderStage {
    match kind {
        ShaderStage::Vertex => naga::ShaderStage::Vertex,
        ShaderStage::Fragment => naga::ShaderStage::Fragment,
        ShaderStage::Compute => naga::ShaderStage::Compute,
    }
}

pub(super) fn to_naga_binding(b: ResourceBinding) -> naga::ResourceBinding {
    naga::ResourceBinding { group: b.group, binding: b.binding }
}

fn from_naga_binding(b: naga::ResourceBinding) -> ResourceBinding {
    ResourceBinding { group: b.group, binding: b.binding }
}

pub(super) fn to_naga_resources(res: &EntryPointResources) -> msl::EntryPointResources {
    let mut out = msl::EntryPointResources {
        resources: Default::default(),
        immediates_buffer: res.immediates_buffer,
        sizes_buffer: res.sizes_buffer,
    };
    for (&binding, target) in &res.resources {
        out.resources.insert(
            to_naga_binding(binding),
            msl::BindTarget {
                buffer: target.buffer,
                texture: target.texture,
                sampler: target.sampler.map(|s| match s {
                    BindSamplerTarget::Resource(slot) => msl::BindSamplerTarget::Resource(slot),
                }),
                external_texture: target.external_texture.map(|BindExternalTextureTarget { planes, params }| {
                    msl::BindExternalTextureTarget { planes, params }
                }),
                mutable: target.mutable,
            },
        );
    }
    out
}

fn to_naga_lengths(
    lengths: &BTreeMap<ResourceBinding, u32>,
) -> naga::FastHashMap<naga::ResourceBinding, u32> {
    lengths.iter().map(|(&k, &v)| (to_naga_binding(k), v)).collect()
}

/// Registers the Naga WGSL->MSL compiler hook once.
#[inline]
pub(super) fn register() {
    if wgsl_compiler_hooks().is_some() {
        return;
    }
    register_cold();
}

#[cold]
#[inline(never)]
fn register_cold() {
    register_wgsl_compiler_hooks(WgslCompilerHooks {
        parse: parse_wgsl,
        compile_stage,
        translate_raw,
        derive_layout: super::derive::derive_layout_naga,
    });
}

fn parse_wgsl(label: &str, source: &str) -> Result<ParsedIr, String> {
    let module = naga::front::wgsl::parse_str(source)
        .map_err(|e| format!("{label}: {}", e.emit_to_string(source)))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .map_err(|e| format!("{label}: {}", e.emit_to_string(source)))?;
    Ok(Box::new(NagaParsed { module, info }))
}

fn resolve_entry_point_name(module: &naga::Module, point: &Point<'_>) -> Result<String, String> {
    let kind = to_naga_stage(point.kind);
    match point.entry {
        Some(name) => Ok(name.to_string()),
        None => {
            let mut eps = module.entry_points.iter().filter(|e| e.stage == kind);
            match (eps.next(), eps.next()) {
                (Some(ep), None) => Ok(ep.name.clone()),
                _ => Err(format!("no single {:?} entry point", point.kind)),
            }
        }
    }
}

fn compile_stage(
    shared: &Shared,
    ir: &Ir,
    parsed: &ParsedIr,
    point: &Point<'_>,
    layout: &LayoutRaw,
    stage_index: usize,
    points: bool,
) -> Result<Compiled, CompileError> {
    let NagaParsed { module, info } = parsed_module(parsed).map_err(CompileError::internal)?;
    let naga_kind = to_naga_stage(point.kind);
    let name = resolve_entry_point_name(module, point).map_err(CompileError::internal)?;
    let constants: naga::back::PipelineConstants =
        point.constants.iter().map(|&(k, v)| (k.to_string(), v)).collect();
    let (module, info) = process_overrides(module, info, Some((naga_kind, &name)), &constants)
        .map_err(|e| CompileError::internal(format!("{name}: overrides: {e:?}")))?;
    if let Some(ep_index) = module.entry_points.iter().position(|e| e.stage == naga_kind && e.name == name) {
        super::arg_buffer::validate_stage_binding_arrays(
            &module,
            &info,
            ir.source(),
            &name,
            ep_index,
            layout,
            shared.device_features,
        )
        .map_err(CompileError::validation)?;
        validate_stage_ray_query(
            &module,
            &info,
            ir.source(),
            &name,
            ep_index,
            layout,
            shared.device_features,
        )
        .map_err(CompileError::validation)?;
    }
    let naga_resources = to_naga_resources(&layout.stages[stage_index]);
    let naga_lengths = to_naga_lengths(&layout.binding_array_lengths);
    let start = shared.msl_lang();
    let ((library, msl), used) = crate::msl_version::compile_with_fallback(start, |lang| {
        let msl = write_msl(
            &module,
            &info,
            &ir.checks,
            naga_kind,
            &name,
            &naga_resources,
            &naga_lengths,
            points,
            lang,
        )
        .map_err(crate::msl_version::AttemptError::translate)?;
        let compile = MTLCompileOptions::new();
        compile.setLanguageVersion(super::device::metal_language_version(lang));
        compile.setPreserveInvariance(true);
        let library = shared
            .device
            .newLibraryWithSource_options_error(&NSString::from_str(&msl.source), Some(&compile))
            .map_err(|e| {
                let raw = e.localizedDescription().to_string();
                let formatted = format!("{}: Metal: {raw}", msl.function);
                crate::msl_version::AttemptError::compile(raw, formatted)
            })?;
        Ok((library, msl))
    })
    .map_err(CompileError::internal)?;
    if used < start {
        shared.lower_msl_lang(used);
    }
    let function = function(&library, &msl.function).map_err(CompileError::internal)?;
    Ok(Compiled {
        function,
        sized: msl.sized,
        workgroup: msl.workgroup,
        workgroup_memory: msl.workgroup_memory,
        from_builtin: false,
    })
}

fn translate_raw(
    parsed: &ParsedIr,
    checks: &wgpu::ShaderRuntimeChecks,
    point: &Point<'_>,
    resources: &EntryPointResources,
    binding_array_lengths: &BTreeMap<ResourceBinding, u32>,
    points: bool,
    lang: (u8, u8),
) -> Result<Msl, String> {
    let NagaParsed { module, info } = parsed_module(parsed)?;
    let naga_kind = to_naga_stage(point.kind);
    let name = resolve_entry_point_name(module, point)?;
    let constants: naga::back::PipelineConstants =
        point.constants.iter().map(|&(k, v)| (k.to_string(), v)).collect();
    let (module, info) = process_overrides(module, info, Some((naga_kind, &name)), &constants)
        .map_err(|e| format!("{name}: overrides: {e:?}"))?;
    let naga_resources = to_naga_resources(resources);
    let naga_lengths = to_naga_lengths(binding_array_lengths);
    write_msl(&module, &info, checks, naga_kind, &name, &naga_resources, &naga_lengths, points, lang)
}

#[allow(clippy::too_many_arguments)]
fn write_msl(
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
    checks: &wgpu::ShaderRuntimeChecks,
    kind: naga::ShaderStage,
    name: &str,
    resources: &msl::EntryPointResources,
    binding_array_lengths: &naga::FastHashMap<naga::ResourceBinding, u32>,
    points: bool,
    lang: (u8, u8),
) -> Result<Msl, String> {
    let policy = if checks.bounds_checks { BoundsCheckPolicy::Restrict } else { BoundsCheckPolicy::Unchecked };
    let options = msl::Options {
        lang_version: lang,
        inline_samplers: Default::default(),
        spirv_cross_compatibility: false,
        fake_missing_bindings: false,
        per_entry_point_map: msl::EntryPointResourceMap::from([(name.to_string(), resources.clone())]),
        bounds_check_policies: BoundsCheckPolicies {
            index: policy,
            buffer: policy,
            image_load: policy,
            binding_array: BoundsCheckPolicy::Unchecked,
        },
        zero_initialize_workgroup_memory: true,
        force_loop_bounding: checks.force_loop_bounding,
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: checks.mesh_shader_primitive_indices_clamp,
        emit_int_div_checks: checks.int_div_checks,
        ray_query_initialization_tracking: checks.ray_query_initialization_tracking,
    };
    let pipeline = msl::PipelineOptions {
        entry_point: Some((kind, name.to_string())),
        allow_and_force_point_size: points,
        vertex_pulling_transform: false,
        vertex_buffer_mappings: Vec::new(),
        binding_array_length_map: binding_array_lengths.clone(),
    };
    let (source, translated) =
        msl::write_string(module, info, &options, &pipeline).map_err(|e| format!("{name}: MSL: {e:?}"))?;
    let function = translated
        .entry_point_names
        .first()
        .ok_or_else(|| format!("{name}: no translated entry point"))?
        .as_ref()
        .map_err(|e| format!("{name}: {e}"))?
        .clone();
    // The sizes buffer holds one length per scalar storage global, or `n` consecutive lengths for
    // a storage `binding_array`, in `module.global_variables` order, matching Naga's `_mslBufferSizes`.
    let mut sized = Vec::new();
    for (_, g) in module.global_variables.iter() {
        if !matches!(g.space, naga::AddressSpace::Uniform | naga::AddressSpace::Storage { .. }) {
            continue;
        }
        if !module.types[g.ty].inner.needs_host_buffer_byte_size(&module.types) {
            continue;
        }
        let Some(br) = g.binding else { continue };
        let n = match module.types[g.ty].inner {
            naga::TypeInner::BindingArray { size, .. } => {
                let from_shader = match size {
                    naga::ArraySize::Constant(c) => c.get(),
                    naga::ArraySize::Pending(_) | naga::ArraySize::Dynamic => 0,
                };
                let from_layout = binding_array_lengths.get(&br).copied().unwrap_or(0);
                crate::binding_array::binding_array_naga_count(from_shader, from_layout)
            }
            _ => 1,
        };
        let rb = from_naga_binding(br);
        sized.extend((0..n).map(|idx| (rb, idx)));
    }
    let ep_index = module.entry_points.iter().position(|e| e.stage == kind && e.name == name);
    let workgroup = ep_index.map_or([1; 3], |i| module.entry_points[i].workgroup_size);
    // Naga emits each used `var<workgroup>` global as a `threadgroup` kernel parameter in
    // `module.global_variables` order (`naga` MSL writer), matching `wgpu-hal`'s `wg_memory_sizes`.
    let workgroup_memory = if kind == naga::ShaderStage::Compute
        && let Some(ep_index) = ep_index
    {
        let ep_info = info.get_entry_point(ep_index);
        module
            .global_variables
            .iter()
            .filter(|&(handle, var)| var.space == naga::AddressSpace::WorkGroup && !ep_info[handle].is_empty())
            .map(|(_, var)| module.types[var.ty].inner.size(module.to_ctx()))
            .collect()
    } else {
        Vec::new()
    };
    Ok(Msl { source, function, sized, workgroup, workgroup_memory })
}

/// Validates ray-query Naga capabilities and `acceleration_structure` layout parity for `ep_index`.
fn validate_stage_ray_query(
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
    source: &str,
    ep_name: &str,
    ep_index: usize,
    layout: &LayoutRaw,
    device_features: wgpu::Features,
) -> Result<(), String> {
    let ep_info = info.get_entry_point(ep_index);
    let mut uses_ray_query = module.types.iter().any(|(_, ty)| {
        matches!(ty.inner, naga::TypeInner::RayQuery { .. } | naga::TypeInner::AccelerationStructure { .. })
    });
    for (handle, var) in module.global_variables.iter() {
        if ep_info[handle].is_empty() {
            continue;
        }
        let Some(br) = var.binding else { continue };
        let shader_as = match module.types[var.ty].inner {
            naga::TypeInner::AccelerationStructure { vertex_return } => Some(vertex_return),
            _ => None,
        };
        if let Some(vertex_return) = shader_as {
            uses_ray_query = true;
            crate::ray_query::require_binding_features(device_features, vertex_return, ep_name)?;
        }
        if let Some(entry) = layout.entry(br.group, br.binding) {
            let layout_as = match entry.ty {
                wgpu::BindingType::AccelerationStructure { vertex_return } => Some(vertex_return),
                _ => None,
            };
            if shader_as != layout_as {
                return Err(format!(
                    "{ep_name}: @group({}) @binding({}) acceleration_structure ({shader_as:?}) does not match pipeline layout ({layout_as:?})",
                    br.group, br.binding,
                ));
            }
        }
    }
    if uses_ray_query {
        let mut caps = Capabilities::all();
        caps.set(Capabilities::RAY_QUERY, device_features.contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY));
        caps.set(
            Capabilities::RAY_HIT_VERTEX_POSITION,
            device_features.contains(wgpu::Features::EXPERIMENTAL_RAY_HIT_VERTEX_RETURN),
        );
        Validator::new(ValidationFlags::all(), caps)
            .validate(module)
            .map_err(|e| format!("{ep_name}: {}", e.emit_to_string(source)))?;
    }
    Ok(())
}

/// The MSL this backend compiles `wgsl`'s `vs` and `fs` to, in MSL `lang`, for a render
/// pipeline whose one bind group has `entries`.
#[doc(hidden)]
pub fn render_msl(
    wgsl: &str,
    entries: &[crate::BindGroupLayoutEntry],
    lang: (u8, u8),
) -> [String; 2] {
    register();
    let ir = super::shader::Ir::parse("render_msl", wgsl, wgpu::ShaderRuntimeChecks::checked());
    #[cfg(not(wgpu_backend))]
    let converted: Vec<wgpu::BindGroupLayoutEntry> = entries
        .iter()
        .map(super::exports::convert::to_wgpu_bgl_entry)
        .collect();
    #[cfg(not(wgpu_backend))]
    let entries: &[wgpu::BindGroupLayoutEntry] = &converted;
    let group = super::layout::BindGroupLayout::from_entries_unchecked(entries);
    let layout = super::layout::PipelineLayout::try_from_groups(&[Some(&group)], 0)
        .unwrap_or_else(|e| panic!("{e}"));
    [
        (super::shader::ShaderStage::Vertex, "vs", 0),
        (super::shader::ShaderStage::Fragment, "fs", 1),
    ]
    .map(|(kind, entry, s)| {
        let point = super::shader::Point {
            kind,
            entry: Some(entry),
            constants: &[],
        };
        super::shader::translate_with_lengths(
            &ir,
            &point,
            &layout.raw.stages[s],
            &layout.raw.binding_array_lengths,
            false,
            lang,
        )
        .unwrap_or_else(|e| panic!("{e}"))
        .source
    })
}