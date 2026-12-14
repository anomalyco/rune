//! Shader modules stay naga IR until a pipeline names an entry point; then naga translates it
//! to MSL with the pipeline layout's slots and Metal compiles it, as wgpu-hal does. A pipeline
//! of Rune's own (`builtin`) takes that function precompiled instead, and a module whose every
//! pipeline is one of those is never parsed. A module from a precompiled `.metallib`
//! (`create_shader_module_passthrough`) skips both: its functions are looked up by name, and
//! must read no sizes buffer.

#![allow(unsafe_code)]

use std::ffi::{c_int, c_ulong, c_void};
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

use super::layout::LayoutRaw;
use super::{Obj, Shared, builtin, send_sync};

/// Compact `fmt::Debug` stub for `wgpu::custom` Metal wrappers so `Dyn*` vtables do not pull
/// derived `Debug` formatting code (such as `naga::Module` / `ModuleInfo` or `wgpu::Limits`)
/// into Apple binaries.
macro_rules! debug_stub {
    ($($t:ident),+ $(,)?) => {
        $(
            impl std::fmt::Debug for $t {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.debug_struct(stringify!($t)).finish_non_exhaustive()
                }
            }
        )+
    };
}
pub(super) use debug_stub;

pub(crate) enum ShaderModule {
    Naga(Box<Ir>),
    /// A precompiled library, or why Metal refused it, and its entry points' workgroup sizes.
    Library { library: Result<Obj<dyn MTLLibrary>, String>, entries: Vec<(String, [u32; 3])> },
}
send_sync!(ShaderModule);

/// A WGSL module, validated when first needed, and the runtime checks its MSL keeps.
pub(crate) struct Ir {
    label: String,
    source: String,
    pub(super) hash: blake3::Hash,
    parsed: OnceLock<Result<(naga::Module, naga::valid::ModuleInfo), String>>,
    pub(super) checks: wgpu::ShaderRuntimeChecks,
}
debug_stub!(ShaderModule, Ir);

/// Failure kind returned by `compile` so binding-array capability/layout mismatches route to
/// `ErrorFilter::Validation` while preserving `ErrorFilter::Internal` for compiler failures.
pub(super) struct CompileError(Box<CompileErrorKind>);

pub(super) enum CompileErrorKind {
    Validation(String),
    Internal(String),
}

impl CompileError {
    #[cold]
    #[inline(never)]
    pub(super) fn validation(msg: impl Into<String>) -> Self {
        Self(Box::new(CompileErrorKind::Validation(msg.into())))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn internal(msg: impl Into<String>) -> Self {
        Self(Box::new(CompileErrorKind::Internal(msg.into())))
    }

    pub(super) fn into_kind(self) -> CompileErrorKind {
        *self.0
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<CompileError>() == 8);
    assert!(std::mem::size_of::<Result<(), CompileError>>() == 8);
};

/// An entry point compiled for one pipeline, and the `(binding, array_index)` storage entries
/// whose byte sizes it reads from the sizes buffer, in the order it reads them.
pub(super) struct Compiled {
    pub(super) function: Obj<dyn MTLFunction>,
    pub(super) sized: Vec<(naga::ResourceBinding, u32)>,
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
    pub(super) sized: Vec<(naga::ResourceBinding, u32)>,
    pub(super) workgroup: [u32; 3],
    pub(super) workgroup_memory: Vec<u32>,
}

#[allow(dead_code)]
#[repr(C)]
struct BlockClass([*mut c_void; 32]);

#[link(name = "System")]
unsafe extern "C" {
    static _NSConcreteGlobalBlock: BlockClass;
    fn dispatch_data_create(buffer: NonNull<c_void>, size: usize, queue: *mut c_void, destructor: *const c_void) -> *mut AnyObject;
    fn dispatch_release(object: *mut AnyObject);
}

#[allow(dead_code)]
#[repr(C)]
struct StaticBlockDescriptor {
    reserved: c_ulong,
    size: c_ulong,
}

#[allow(dead_code)]
#[repr(C)]
struct StaticNoopBlock {
    isa: *const c_void,
    flags: c_int,
    reserved: c_int,
    invoke: extern "C" fn(*mut c_void),
    descriptor: *const StaticBlockDescriptor,
}

// SAFETY: Immutable global Objective-C block (`BLOCK_IS_GLOBAL`) with no captures;
// `_Block_copy` / `_Block_release` are no-ops and `invoke` does nothing.
unsafe impl Sync for StaticNoopBlock {}

extern "C" fn noop_dispatch_destructor(_block: *mut c_void) {}

static NOOP_BLOCK_DESCRIPTOR: StaticBlockDescriptor = StaticBlockDescriptor {
    reserved: 0,
    size: std::mem::size_of::<StaticNoopBlock>() as c_ulong,
};

/// `BLOCK_IS_GLOBAL` (`1 << 28`) per the Apple Block ABI Specification.
const BLOCK_IS_GLOBAL: c_int = 1 << 28;

/// Static no-op `dispatch_block_t` destructor for zero-copy `dispatch_data_create` over `'static`
/// bytes without relying on private libdispatch symbols.
static NOOP_DISPATCH_DESTRUCTOR: StaticNoopBlock = StaticNoopBlock {
    // Address of libSystem's `_NSConcreteGlobalBlock` symbol (global block ISA per Apple's Block ABI).
    isa: (&raw const _NSConcreteGlobalBlock).cast(),
    flags: BLOCK_IS_GLOBAL,
    reserved: 0,
    invoke: noop_dispatch_destructor,
    descriptor: &NOOP_BLOCK_DESCRIPTOR,
};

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

pub(super) fn compile(
    shared: &Shared,
    stage: &Stage<'_>,
    layout: &LayoutRaw,
    stage_index: usize,
    points: bool,
) -> Result<Compiled, CompileError> {
    let resources = &layout.stages[stage_index];
    let Some(shader) = stage.module.as_custom::<ShaderModule>() else {
        return Err(CompileError::validation("shader module does not belong to Rune's Metal backend"));
    };
    match shader {
        ShaderModule::Naga(ir) => {
            let point = Point { kind: stage.kind, entry: stage.entry, constants: stage.constants };
            if !layout.has_binding_arrays() {
                let key = builtin::key(ir, &point, resources, points);
                if let Some(compiled) = builtin::find(shared, &key) {
                    return Ok(compiled);
                }
                builtin::capture(ir, &point, resources, points, &key);
            }
            let (module, info) = ir.try_parsed().map_err(CompileError::internal)?;
            let name = resolve_entry_point_name(module, &point).map_err(CompileError::internal)?;
            let constants: naga::back::PipelineConstants =
                point.constants.iter().map(|&(k, v)| (k.to_string(), v)).collect();
            let (module, info) = process_overrides(module, info, Some((point.kind, &name)), &constants)
                .map_err(|e| CompileError::internal(format!("{name}: overrides: {e:?}")))?;
            if let Some(ep_index) = module.entry_points.iter().position(|e| e.stage == point.kind && e.name == name) {
                super::arg_buffer::validate_stage_binding_arrays(
                    &module,
                    &info,
                    &ir.source,
                    &name,
                    ep_index,
                    layout,
                    shared.device_features,
                )
                .map_err(CompileError::validation)?;
                super::ray_query::validate_stage_ray_query(
                    &module,
                    &info,
                    &ir.source,
                    &name,
                    ep_index,
                    layout,
                    shared.device_features,
                )
                .map_err(CompileError::validation)?;
            }
            let start = shared.msl_lang();
            let ((library, msl), used) = crate::msl_version::compile_with_fallback(start, |lang| {
                let msl = write_msl(
                    &module,
                    &info,
                    &ir.checks,
                    point.kind,
                    &name,
                    resources,
                    &layout.binding_array_lengths,
                    points,
                    lang,
                )
                .map_err(crate::msl_version::AttemptError::translate)?;
                let compile = MTLCompileOptions::new();
                compile.setLanguageVersion(super::device::metal_language_version(lang));
                compile.setPreserveInvariance(true);
                let library = shared.device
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
        ShaderModule::Library { library, entries } => {
            let library = library.as_ref().map_err(|e| CompileError::internal(format!("metallib: {e}")))?;
            if resources.sizes_buffer.is_some() {
                return Err(CompileError::internal("a precompiled library can't read storage buffers' sizes"));
            }
            let (name, workgroup) = match stage.entry {
                Some(name) => entries.iter().find(|(n, _)| n == name).ok_or_else(|| CompileError::internal(format!("no entry point {name}")))?,
                None => match entries.as_slice() {
                    [entry] => entry,
                    _ => return Err(CompileError::internal(format!("no single {:?} entry point", stage.kind))),
                },
            };
            let function = function(library, name).map_err(CompileError::internal)?;
            Ok(Compiled { function, sized: Vec::new(), workgroup: *workgroup, workgroup_memory: Vec::new(), from_builtin: false })
        }
    }
}

/// Loads a `.metallib` from `bytes` via `dispatch_data_create` with `destructor` (`null()`
/// copies `bytes`; a global no-op block references `'static` bytes in place).
///
/// # Safety
/// When `destructor` is non-null, `bytes` must remain valid for the entire lifetime of the
/// returned `MTLLibrary`, and `destructor` must point to a valid Objective-C `dispatch_block_t`.
unsafe fn library_with_destructor(
    shared: &Shared,
    bytes: &[u8],
    destructor: *const c_void,
) -> Result<Obj<dyn MTLLibrary>, String> {
    // A slice's pointer is never null, even when it is empty, so emptiness is checked by length.
    if bytes.is_empty() { return Err("an empty metallib".into()) }
    // SAFETY: caller upholds `bytes` and `destructor` lifetime invariants; `dispatch_release`
    // drops our ref after Metal finishes reading `data`.
    unsafe {
        let data = dispatch_data_create(NonNull::from(bytes).cast(), bytes.len(), std::ptr::null_mut(), destructor);
        assert!(!data.is_null(), "dispatch data for a metallib");
        let library: Result<Retained<ProtocolObject<dyn MTLLibrary>>, Retained<NSError>> =
            msg_send![&*shared.device, newLibraryWithData: data, error: _];
        dispatch_release(data);
        library.map_err(|e| e.localizedDescription().to_string())
    }
}

/// The library a `.metallib`'s bytes hold, or why Metal refused it.
pub(super) fn library(shared: &Shared, bytes: &[u8]) -> Result<Obj<dyn MTLLibrary>, String> {
    // SAFETY: `DISPATCH_DATA_DESTRUCTOR_DEFAULT` (`null`) makes libdispatch copy `bytes`.
    unsafe { library_with_destructor(shared, bytes, std::ptr::null()) }
}

/// The library a `'static` `.metallib` holds, referencing `bytes` in place without copying.
pub(super) fn library_static(shared: &Shared, bytes: &'static [u8]) -> Result<Obj<dyn MTLLibrary>, String> {
    // SAFETY: `bytes` is `'static` and `NOOP_DISPATCH_DESTRUCTOR` is an immutable global
    // Objective-C `dispatch_block_t` (`BLOCK_IS_GLOBAL`) that leaves `bytes` unfreed.
    unsafe { library_with_destructor(shared, bytes, (&raw const NOOP_DISPATCH_DESTRUCTOR).cast()) }
}

pub(super) fn function(library: &ProtocolObject<dyn MTLLibrary>, name: &str) -> Result<Obj<dyn MTLFunction>, String> {
    library.newFunctionWithName(&NSString::from_str(name)).ok_or_else(|| format!("no function {name}"))
}

fn resolve_entry_point_name(module: &naga::Module, point: &Point<'_>) -> Result<String, String> {
    match point.entry {
        Some(name) => Ok(name.to_string()),
        None => {
            let mut eps = module.entry_points.iter().filter(|e| e.stage == point.kind);
            match (eps.next(), eps.next()) {
                (Some(ep), None) => Ok(ep.name.clone()),
                _ => Err(format!("no single {:?} entry point", point.kind)),
            }
        }
    }
}

/// Translates `point` to MSL `lang`, binding `resources` (without storage binding-array lengths).
pub(super) fn translate(
    ir: &Ir,
    point: &Point<'_>,
    resources: &msl::EntryPointResources,
    points: bool,
    lang: (u8, u8),
) -> Result<Msl, String> {
    translate_with_lengths(ir, point, resources, &Default::default(), points, lang)
}

/// Translates `point` to MSL `lang`, binding `resources` and storage `binding_array_lengths`.
pub(super) fn translate_with_lengths(
    ir: &Ir,
    point: &Point<'_>,
    resources: &msl::EntryPointResources,
    binding_array_lengths: &naga::FastHashMap<naga::ResourceBinding, u32>,
    points: bool,
    lang: (u8, u8),
) -> Result<Msl, String> {
    let (module, info) = ir.try_parsed()?;
    let name = resolve_entry_point_name(module, point)?;
    let constants: naga::back::PipelineConstants =
        point.constants.iter().map(|&(k, v)| (k.to_string(), v)).collect();
    let (module, info) = process_overrides(module, info, Some((point.kind, &name)), &constants)
        .map_err(|e| format!("{name}: overrides: {e:?}"))?;
    write_msl(&module, &info, &ir.checks, point.kind, &name, resources, binding_array_lengths, points, lang)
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
        bounds_check_policies: BoundsCheckPolicies { index: policy, buffer: policy, image_load: policy, binding_array: BoundsCheckPolicy::Unchecked },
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
    let (source, translated) = msl::write_string(module, info, &options, &pipeline).map_err(|e| format!("{name}: MSL: {e:?}"))?;
    let function = translated.entry_point_names.first()
        .ok_or_else(|| format!("{name}: no translated entry point"))?
        .as_ref().map_err(|e| format!("{name}: {e}"))?.clone();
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
        sized.extend((0..n).map(|idx| (br, idx)));
    }
    let ep_index = module.entry_points.iter().position(|e| e.stage == kind && e.name == name);
    let workgroup = ep_index.map_or([1; 3], |i| module.entry_points[i].workgroup_size);
    // Naga emits each used `var<workgroup>` global as a `threadgroup` kernel parameter in
    // `module.global_variables` order (`naga` MSL writer), matching `wgpu-hal`'s `wg_memory_sizes`.
    let workgroup_memory = if kind == naga::ShaderStage::Compute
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
