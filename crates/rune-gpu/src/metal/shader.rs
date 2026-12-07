//! Shader modules stay naga IR until a pipeline names an entry point; then naga translates it
//! to MSL with the pipeline layout's slots and Metal compiles it, as wgpu-hal does. A pipeline
//! of Rune's own (`builtin`) takes that function precompiled instead, and a module whose every
//! pipeline is one of those is never parsed. A module from a precompiled `.metallib`
//! (`create_shader_module_passthrough`) skips both: its functions are looked up by name, and
//! must read no sizes buffer.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::future::ready;
use std::pin::Pin;
use std::ptr::NonNull;
use std::sync::OnceLock;

use objc2_foundation::{NSError, NSString};
use objc2_metal::{MTLCompileOptions, MTLDevice, MTLFunction, MTLLibrary};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use wgpu::custom::*;
use wgpu::naga::{
    self,
    back::{msl, pipeline_constants::process_overrides},
    proc::{BoundsCheckPolicies, BoundsCheckPolicy},
    valid::{Capabilities, ValidationFlags, Validator},
};

use super::{Obj, Shared, builtin, send_sync};

#[derive(Debug)]
pub(crate) enum ShaderModule {
    Naga(Box<Ir>),
    /// A precompiled library, or why Metal refused it, and its entry points' workgroup sizes.
    Library { library: Result<Obj<dyn MTLLibrary>, String>, entries: Vec<(String, [u32; 3])> },
}
send_sync!(ShaderModule);

/// A WGSL module, validated when first needed, and the runtime checks its MSL keeps.
#[derive(Debug)]
pub(crate) struct Ir {
    label: String,
    source: String,
    pub(super) hash: blake3::Hash,
    parsed: OnceLock<Result<(naga::Module, naga::valid::ModuleInfo), String>>,
    pub(super) checks: wgpu::ShaderRuntimeChecks,
}

/// An entry point compiled for one pipeline, and the storage bindings whose byte sizes it reads
/// from the sizes buffer, in the order it reads them.
pub(super) struct Compiled {
    pub(super) function: Obj<dyn MTLFunction>,
    pub(super) sized: Vec<naga::ResourceBinding>,
    /// Threads per workgroup, for a compute entry point.
    pub(super) workgroup: [u32; 3],
    /// Byte size of each `var<workgroup>` global used by a compute entry point, in Naga's MSL parameter order.
    pub(super) workgroup_memory: Vec<u32>,
    /// True when loaded from `builtin_native.metallib` so pipeline creation can retry from WGSL if rejected.
    pub(super) from_builtin: bool,
}

/// One stage of a pipeline, as `compile` needs it.
pub(super) struct Stage<'a> {
    pub(super) module: &'a wgpu::ShaderModule,
    pub(super) entry: Option<&'a str>,
    pub(super) constants: &'a [(&'a str, f64)],
    pub(super) kind: naga::ShaderStage,
}

/// The entry point a stage runs, named or the module's only one of its kind.
pub(super) struct Point<'a> {
    pub(super) kind: naga::ShaderStage,
    pub(super) entry: Option<&'a str>,
    pub(super) constants: &'a [(&'a str, f64)],
}

/// An entry point translated to MSL: the source, the function's name in it, and what `Compiled` keeps.
pub(super) struct Msl {
    pub(super) source: String,
    pub(super) function: String,
    pub(super) sized: Vec<naga::ResourceBinding>,
    pub(super) workgroup: [u32; 3],
    pub(super) workgroup_memory: Vec<u32>,
}

#[link(name = "System")]
unsafe extern "C" {
    fn dispatch_data_create(buffer: NonNull<c_void>, size: usize, queue: *mut c_void, destructor: *mut c_void) -> *mut AnyObject;
    fn dispatch_release(object: *mut AnyObject);
}

impl Ir {
    /// Parses and validates `source` now, unless it is a built-in shader, which parses only if a
    /// pipeline needs a function the precompiled library lacks.
    pub(super) fn new(shared: &Shared, label: &str, source: &str, checks: wgpu::ShaderRuntimeChecks) -> Self {
        let hash = source_hash(source);
        let ir = Ir { label: label.into(), source: source.into(), hash, parsed: OnceLock::new(), checks };
        if !builtin::known(&hash) && let Err(error) = ir.try_parsed() {
            shared.report(wgpu::ErrorFilter::Validation, error.clone());
        }
        ir
    }

    pub(super) fn parse(label: &str, source: &str, checks: wgpu::ShaderRuntimeChecks) -> Self {
        let ir = Ir { label: label.into(), source: source.into(), hash: source_hash(source), parsed: OnceLock::new(), checks };
        ir.parsed();
        ir
    }

    pub(super) fn try_parsed(&self) -> Result<&(naga::Module, naga::valid::ModuleInfo), String> {
        self.parsed
            .get_or_init(|| {
                let (label, source) = (&self.label, &self.source);
                let module = naga::front::wgsl::parse_str(source)
                    .map_err(|e| format!("{label}: {}", e.emit_to_string(source)))?;
                let info = Validator::new(ValidationFlags::all(), Capabilities::all())
                    .validate(&module)
                    .map_err(|e| format!("{label}: {}", e.emit_to_string(source)))?;
                Ok((module, info))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn parsed(&self) -> &(naga::Module, naga::valid::ModuleInfo) {
        self.try_parsed().unwrap_or_else(|error| panic!("{error}"))
    }

    #[cfg(test)]
    pub(super) fn was_parsed(&self) -> bool { self.parsed.get().is_some() }
}

/// BLAKE3 of `source` with each `\r\n` read as `\n`: a built-in shader's WGSL from a checkout
/// with CRLF line endings (one made before `.gitattributes`, or an archive) keys the same
/// precompiled function as an LF one. LF text, the usual case, costs one scan for `\r`.
fn source_hash(source: &str) -> blake3::Hash {
    if !source.as_bytes().contains(&b'\r') {
        return blake3::hash(source.as_bytes());
    }
    let mut hasher = blake3::Hasher::new();
    for (i, line) in source.split("\r\n").enumerate() {
        if i > 0 { hasher.update(b"\n"); }
        hasher.update(line.as_bytes());
    }
    hasher.finalize()
}

impl ShaderModule {
    pub(crate) fn new(shared: &Shared, desc: wgpu::ShaderModuleDescriptor<'_>, checks: wgpu::ShaderRuntimeChecks) -> Self {
        let wgpu::ShaderSource::Wgsl(source) = desc.source else { super::unsupported!("shaders other than WGSL") };
        ShaderModule::Naga(Box::new(Ir::new(shared, desc.label.unwrap_or("shader"), &source, checks)))
    }

    pub(crate) fn passthrough(shared: &Shared, desc: &wgpu::ShaderModuleDescriptorPassthrough<'_>) -> Self {
        let bytes = desc.metallib.as_deref().unwrap_or_else(|| super::unsupported!("passthrough shaders other than a metallib"));
        let entries = desc.entry_points.iter().map(|e| (e.name.to_string(), [e.workgroup_size.0, e.workgroup_size.1, e.workgroup_size.2])).collect();
        ShaderModule::Library { library: library(shared, bytes), entries }
    }

    /// Whether every entry point can make a pipeline: a precompiled library loaded and holds
    /// them all. A module from WGSL already passed validation.
    pub(crate) fn ready(&self) -> bool {
        match self {
            ShaderModule::Naga(ir) => ir.parsed.get().is_none_or(Result::is_ok),
            ShaderModule::Library { library: Ok(library), entries } => {
                let names = library.functionNames();
                entries.iter().all(|(name, _)| names.iter().any(|n| n.to_string() == *name))
            }
            ShaderModule::Library { library: Err(_), .. } => false,
        }
    }
}

impl ShaderModuleInterface for ShaderModule {
    fn get_compilation_info(&self) -> Pin<Box<dyn ShaderCompilationInfoFuture>> {
        Box::pin(ready(wgpu::CompilationInfo { messages: Vec::new() }))
    }
}

pub(super) fn compile(shared: &Shared, stage: &Stage<'_>, resources: &msl::EntryPointResources, points: bool) -> Result<Compiled, String> {
    let shader = stage.module.as_custom::<ShaderModule>().expect("a Metal shader module");
    match shader {
        ShaderModule::Naga(ir) => {
            let point = Point { kind: stage.kind, entry: stage.entry, constants: stage.constants };
            let key = builtin::key(ir, &point, resources, points);
            if let Some(compiled) = builtin::find(shared, &key) {
                return Ok(compiled);
            }
            builtin::capture(ir, &point, resources, points, &key);
            let start = shared.msl_lang();
            let ((library, msl), used) = crate::msl_version::compile_with_fallback(start, |lang| {
                let msl = translate(ir, &point, resources, points, lang)
                    .map_err(crate::msl_version::AttemptError::Translate)?;
                let compile = MTLCompileOptions::new();
                compile.setLanguageVersion(super::device::metal_language_version(lang));
                compile.setPreserveInvariance(true);
                let library = shared.device
                    .newLibraryWithSource_options_error(&NSString::from_str(&msl.source), Some(&compile))
                    .map_err(|e| {
                        let raw = e.localizedDescription().to_string();
                        let formatted = format!("{}: Metal: {raw}", msl.function);
                        crate::msl_version::AttemptError::Compile { raw, formatted }
                    })?;
                Ok((library, msl))
            })?;
            if used < start {
                shared.lower_msl_lang(used);
            }
            let function = function(&library, &msl.function)?;
            Ok(Compiled {
                function,
                sized: msl.sized,
                workgroup: msl.workgroup,
                workgroup_memory: msl.workgroup_memory,
                from_builtin: false,
            })
        }
        ShaderModule::Library { library, entries } => {
            let library = library.as_ref().map_err(|e| format!("metallib: {e}"))?;
            if resources.sizes_buffer.is_some() {
                return Err("a precompiled library can't read storage buffers' sizes".into());
            }
            let (name, workgroup) = match stage.entry {
                Some(name) => entries.iter().find(|(n, _)| n == name).ok_or_else(|| format!("no entry point {name}"))?,
                None => match entries.as_slice() {
                    [entry] => entry,
                    _ => return Err(format!("no single {:?} entry point", stage.kind)),
                },
            };
            Ok(Compiled { function: function(library, name)?, sized: Vec::new(), workgroup: *workgroup, workgroup_memory: Vec::new(), from_builtin: false })
        }
    }
}

/// The library a `.metallib`'s bytes hold, or why Metal refused it.
pub(super) fn library(shared: &Shared, bytes: &[u8]) -> Result<Obj<dyn MTLLibrary>, String> {
    // A slice's pointer is never null, even when it is empty, so emptiness is checked by length.
    if bytes.is_empty() { return Err("an empty metallib".into()) }
    // SAFETY: `bytes` is valid for its nonzero length; dispatch copies it (the default
    // destructor), and the data object is released after Metal has read it.
    unsafe {
        let data = dispatch_data_create(NonNull::from(bytes).cast(), bytes.len(), std::ptr::null_mut(), std::ptr::null_mut());
        assert!(!data.is_null(), "dispatch data for a metallib");
        let library: Result<Retained<ProtocolObject<dyn MTLLibrary>>, Retained<NSError>> =
            msg_send![&*shared.device, newLibraryWithData: data, error: _];
        dispatch_release(data);
        library.map_err(|e| e.localizedDescription().to_string())
    }
}

pub(super) fn function(library: &ProtocolObject<dyn MTLLibrary>, name: &str) -> Result<Obj<dyn MTLFunction>, String> {
    library.newFunctionWithName(&NSString::from_str(name)).ok_or_else(|| format!("no function {name}"))
}

/// Translates `point` to MSL `lang`, binding `resources`.
pub(super) fn translate(ir: &Ir, point: &Point<'_>, resources: &msl::EntryPointResources, points: bool, lang: (u8, u8)) -> Result<Msl, String> {
    let (module, info) = ir.try_parsed()?;
    let checks = &ir.checks;
    let name = match point.entry {
        Some(name) => name.to_string(),
        None => {
            let mut eps = module.entry_points.iter().filter(|e| e.stage == point.kind);
            match (eps.next(), eps.next()) {
                (Some(ep), None) => ep.name.clone(),
                _ => return Err(format!("no single {:?} entry point", point.kind)),
            }
        }
    };
    let constants: naga::back::PipelineConstants = point.constants.iter().map(|&(k, v)| (k.to_string(), v)).collect();
    let (module, info) = process_overrides(module, info, Some((point.kind, &name)), &constants)
        .map_err(|e| format!("{name}: overrides: {e:?}"))?;
    let policy = if checks.bounds_checks { BoundsCheckPolicy::Restrict } else { BoundsCheckPolicy::Unchecked };
    let options = msl::Options {
        lang_version: lang,
        inline_samplers: Default::default(),
        spirv_cross_compatibility: false,
        fake_missing_bindings: false,
        per_entry_point_map: msl::EntryPointResourceMap::from([(name.clone(), resources.clone())]),
        bounds_check_policies: BoundsCheckPolicies { index: policy, buffer: policy, image_load: policy, binding_array: BoundsCheckPolicy::Unchecked },
        zero_initialize_workgroup_memory: true,
        force_loop_bounding: checks.force_loop_bounding,
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: checks.mesh_shader_primitive_indices_clamp,
        emit_int_div_checks: checks.int_div_checks,
        ray_query_initialization_tracking: checks.ray_query_initialization_tracking,
    };
    let pipeline = msl::PipelineOptions {
        entry_point: Some((point.kind, name.clone())),
        allow_and_force_point_size: points,
        vertex_pulling_transform: false,
        vertex_buffer_mappings: Vec::new(),
        binding_array_length_map: Default::default(),
    };
    let (source, translated) = msl::write_string(&module, &info, &options, &pipeline).map_err(|e| format!("{name}: MSL: {e:?}"))?;
    let function = translated.entry_point_names.first()
        .ok_or_else(|| format!("{name}: no translated entry point"))?
        .as_ref().map_err(|e| format!("{name}: {e}"))?.clone();
    // The sizes buffer holds one length per global that needs it, in global order, as naga reads it.
    let sized = module.global_variables.iter()
        .filter(|(_, g)| matches!(g.space, naga::AddressSpace::Uniform | naga::AddressSpace::Storage { .. }))
        .filter(|(_, g)| module.types[g.ty].inner.needs_host_buffer_byte_size(&module.types))
        .filter_map(|(_, g)| g.binding)
        .collect();
    let ep_index = module.entry_points.iter().position(|e| e.stage == point.kind && e.name == name);
    let workgroup = ep_index.map_or([1; 3], |i| module.entry_points[i].workgroup_size);
    // Naga emits each used `var<workgroup>` global as a `threadgroup` kernel parameter in
    // `module.global_variables` order (`naga` MSL writer), matching `wgpu-hal`'s `wg_memory_sizes`.
    let workgroup_memory = if point.kind == naga::ShaderStage::Compute
        && let Some(ep_index) = ep_index
    {
        let ep_info = info.get_entry_point(ep_index);
        module.global_variables.iter()
            .filter(|&(handle, var)| var.space == naga::AddressSpace::WorkGroup && !ep_info[handle].is_empty())
            .map(|(_, var)| module.types[var.ty].inner.size(module.to_ctx()))
            .collect()
    } else {
        Vec::new()
    };
    Ok(Msl { source, function, sized, workgroup, workgroup_memory })
}
