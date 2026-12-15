//! Shader modules stay lazily parsed WGSL until a pipeline names an entry point; then the
//! registered WGSL compiler hook (`wgsl_compiler`) translates it to MSL with the pipeline
//! layout's slots and Metal compiles it, as wgpu-hal does. A pipeline of Rune's own (`builtin`)
//! takes that function precompiled from `builtin_native*.metallib` instead, and a module whose
//! every pipeline is one of those is never parsed. A module from a precompiled `.metallib`
//! (`create_shader_module_passthrough`) skips both: its functions are looked up by name, and
//! must read no sizes buffer.
//!
//! Routing runtime WGSL compilation through a [`OnceLock`] hook (`WGSL_COMPILER_HOOK`) keeps
//! `naga` completely out of the call graph for built-in shaders so Thin LTO strips `naga` when
//! an app uses only Rune's 46 precompiled shaders (and builds without `metal-wgsl-compiler`
//! omit `naga/msl-out` and `wgpu-naga-bridge` from `rune-gpu` entirely).

#![allow(unsafe_code)]

use std::any::Any;
use std::collections::BTreeMap;
use std::ffi::{c_int, c_ulong, c_void};
use std::future::ready;
use std::pin::Pin;
use std::ptr::NonNull;
use std::sync::{Arc, OnceLock};

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_foundation::{NSError, NSString};
use objc2_metal::{MTLFunction, MTLLibrary};
use wgpu::custom::*;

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

/// Metal binding slot index (matches `naga::back::msl::Slot`).
pub(super) type Slot = u8;

/// `@group(g) @binding(b)` resource coordinate.
///
/// Field names, order, and `Debug` output match `naga::ResourceBinding` byte-for-byte so
/// [`builtin::key`] produces identical hashes with or without `naga`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct ResourceBinding {
    pub(super) group: u32,
    pub(super) binding: u32,
}

/// Shader pipeline stage.
///
/// Variant names and `Debug` output match `naga::ShaderStage` byte-for-byte so [`builtin::key`]
/// produces identical hashes with or without `naga`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShaderStage {
    Vertex,
    Fragment,
    Compute,
}

/// Metal sampler binding target (matches `naga::back::msl::BindSamplerTarget` `Debug` output).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum BindSamplerTarget {
    Resource(Slot),
}

/// Metal external-texture slot tuple (matches `naga::back::msl::BindExternalTextureTarget`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct BindExternalTextureTarget {
    pub(super) planes: [Slot; 3],
    pub(super) params: Slot,
}

/// Per-binding Metal slot assignment.
///
/// Field names, order, and `Debug` output match `naga::back::msl::BindTarget` byte-for-byte.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct BindTarget {
    pub(super) buffer: Option<Slot>,
    pub(super) texture: Option<Slot>,
    pub(super) sampler: Option<BindSamplerTarget>,
    pub(super) external_texture: Option<BindExternalTextureTarget>,
    pub(super) mutable: bool,
}

/// Per-entry-point Metal binding table.
///
/// Field names, order, and `Debug` output match `naga::back::msl::EntryPointResources`
/// byte-for-byte so [`builtin::key`] matches `builtin_table.rs` without referencing `naga`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct EntryPointResources {
    pub(super) resources: BTreeMap<ResourceBinding, BindTarget>,
    pub(super) immediates_buffer: Option<Slot>,
    pub(super) sizes_buffer: Option<Slot>,
}

/// Type-erased parsed shader IR so `ShaderModule` / `Ir` drop glue never references `naga` types
/// when no runtime WGSL compiler hook is registered.
pub(super) type ParsedIr = Box<dyn Any + Send + Sync>;

/// Function-pointer dispatch table for runtime WGSL parsing, validation, pipeline-layout
/// derivation, and MSL compilation on Rune's native Metal backend.
#[allow(clippy::type_complexity)]
pub(super) struct WgslCompilerHooks {
    pub(super) parse: fn(label: &str, source: &str) -> Result<ParsedIr, String>,
    pub(super) compile_stage: fn(
        shared: &Shared,
        ir: &Ir,
        parsed: &ParsedIr,
        point: &Point<'_>,
        layout: &LayoutRaw,
        stage_index: usize,
        points: bool,
    ) -> Result<Compiled, CompileError>,
    pub(super) translate_raw: fn(
        parsed: &ParsedIr,
        checks: &wgpu::ShaderRuntimeChecks,
        point: &Point<'_>,
        resources: &EntryPointResources,
        binding_array_lengths: &BTreeMap<ResourceBinding, u32>,
        points: bool,
        lang: (u8, u8),
    ) -> Result<Msl, String>,
    pub(super) derive_layout: fn(
        uses: &[super::derive::Use<'_>],
        device_features: wgpu::Features,
        device_limits: crate::binding_array::BindingArrayLimits,
        ray_query_limits: crate::ray_query::RayQueryLimits,
    ) -> Result<Arc<LayoutRaw>, String>,
}

static WGSL_COMPILER_HOOK: OnceLock<WgslCompilerHooks> = OnceLock::new();

/// Registers the runtime WGSL->MSL compiler hook table once; concurrent or duplicate calls are
/// no-ops.
#[cfg(feature = "metal-wgsl-compiler")]
#[inline]
pub(super) fn register_wgsl_compiler_hooks(hooks: WgslCompilerHooks) {
    WGSL_COMPILER_HOOK.set(hooks).ok();
}

/// Returns the registered WGSL compiler hook table, or `None` when unregistered (or when the
/// `metal-wgsl-compiler` feature is disabled).
#[inline(always)]
pub(super) fn wgsl_compiler_hooks() -> Option<&'static WgslCompilerHooks> {
    WGSL_COMPILER_HOOK.get()
}

/// Formats an actionable error when a non-builtin WGSL shader requires runtime compilation without
/// a registered WGSL compiler hook.
#[cold]
#[inline(never)]
pub(super) fn missing_wgsl_compiler_error(label: &str) -> String {
    #[cfg(feature = "metal-wgsl-compiler")]
    {
        format!(
            "{label}: runtime WGSL compilation on Rune's native Metal backend requires registering the WGSL compiler hook (call `rune_gpu::register_metal_wgsl_compiler()` or enable `wgpu-metal-fallback`)"
        )
    }
    #[cfg(not(feature = "metal-wgsl-compiler"))]
    {
        format!(
            "{label}: runtime WGSL compilation on Rune's native Metal backend requires Rune's `metal-wgsl-compiler` feature"
        )
    }
}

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
    pub(super) hash: rune_core::blake3::Hash,
    parsed: OnceLock<Result<ParsedIr, String>>,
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
    pub(super) sized: Vec<(ResourceBinding, u32)>,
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
    pub(super) kind: ShaderStage,
}

/// The entry point a stage runs, named or the module's only one of its kind.
pub(super) struct Point<'a> {
    pub(super) kind: ShaderStage,
    pub(super) entry: Option<&'a str>,
    pub(super) constants: &'a [(&'a str, f64)],
}

/// An entry point translated to MSL: the source, the function's name in it, and what `Compiled` keeps.
pub(super) struct Msl {
    pub(super) source: String,
    pub(super) function: String,
    pub(super) sized: Vec<(ResourceBinding, u32)>,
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
        Self::new_with_hooks(shared, label, source, checks, wgsl_compiler_hooks())
    }

    pub(super) fn new_with_hooks(
        shared: &Shared,
        label: &str,
        source: &str,
        checks: wgpu::ShaderRuntimeChecks,
        hooks: Option<&WgslCompilerHooks>,
    ) -> Self {
        let hash = source_hash(source);
        let ir = Ir { label: label.into(), source: source.into(), hash, parsed: OnceLock::new(), checks };
        if !builtin::known(&hash) && let Err(error) = ir.try_parsed_with(hooks) {
            shared.report(wgpu::ErrorFilter::Validation, error.clone());
        }
        ir
    }

    #[cfg(feature = "metal-wgsl-compiler")]
    pub(super) fn parse(label: &str, source: &str, checks: wgpu::ShaderRuntimeChecks) -> Self {
        super::wgsl_compiler::register();
        let ir = Ir { label: label.into(), source: source.into(), hash: source_hash(source), parsed: OnceLock::new(), checks };
        ir.parsed();
        ir
    }

    #[cfg_attr(not(feature = "metal-wgsl-compiler"), allow(dead_code))]
    pub(super) fn source(&self) -> &str {
        &self.source
    }

    #[cfg(feature = "metal-wgsl-compiler")]
    pub(super) fn try_parsed(&self) -> Result<&ParsedIr, String> {
        self.try_parsed_with(wgsl_compiler_hooks())
    }

    pub(super) fn try_parsed_with(&self, hooks: Option<&WgslCompilerHooks>) -> Result<&ParsedIr, String> {
        self.parsed
            .get_or_init(|| {
                let Some(hooks) = hooks else {
                    return Err(missing_wgsl_compiler_error(&self.label));
                };
                (hooks.parse)(&self.label, &self.source)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    #[cfg(feature = "metal-wgsl-compiler")]
    fn parsed(&self) -> &ParsedIr {
        self.try_parsed().unwrap_or_else(|error| panic!("{error}"))
    }

    #[cfg(test)]
    pub(super) fn was_parsed(&self) -> bool {
        self.parsed.get().is_some()
    }

    pub(super) fn ready(&self) -> bool {
        self.parsed.get().is_none_or(Result::is_ok)
    }
}

/// Parses a pre-hashed `"b3:<64 hex>"` sentinel emitted by WGSL-compiler-free Apple builds
/// directly into its 32-byte BLAKE3 digest so built-in `.metallib` lookups match identically
/// without embedding raw `.wgsl` text in `__TEXT,__const`.
fn parse_prebuilt_blake3(source: &str) -> Option<rune_core::blake3::Hash> {
    let hex = source.strip_prefix("b3:")?.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(hex.chunks_exact(2)) {
        *slot = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    Some(rune_core::blake3::Hash::from_bytes(out))
}

/// BLAKE3 of `source` with each `\r\n` read as `\n`: a built-in shader's WGSL from a checkout
/// with CRLF line endings (one made before `.gitattributes`, or an archive) keys the same
/// precompiled function as an LF one. LF text, the usual case, costs one scan for `\r`.
/// Pre-hashed `"b3:<64 hex>"` sentinels decode straight into their 32-byte digest.
pub(super) fn source_hash(source: &str) -> rune_core::blake3::Hash {
    if let Some(prehashed) = parse_prebuilt_blake3(source) {
        return prehashed;
    }
    if !source.as_bytes().contains(&b'\r') {
        return rune_core::blake3::hash(source.as_bytes());
    }
    let mut hasher = rune_core::blake3::Hasher::new();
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
            ShaderModule::Naga(ir) => ir.ready(),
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
    compile_with_hooks(shared, stage, layout, stage_index, points, wgsl_compiler_hooks())
}

pub(super) fn compile_direct(
    shared: &Shared,
    shader: &ShaderModule,
    point: Point<'_>,
    layout: &LayoutRaw,
    stage_index: usize,
    points: bool,
) -> Result<Compiled, CompileError> {
    compile_shader_with_hooks(shared, shader, point, layout, stage_index, points, wgsl_compiler_hooks())
}

pub(super) fn compile_with_hooks(
    shared: &Shared,
    stage: &Stage<'_>,
    layout: &LayoutRaw,
    stage_index: usize,
    points: bool,
    hooks: Option<&WgslCompilerHooks>,
) -> Result<Compiled, CompileError> {
    let Some(shader) = stage.module.as_custom::<ShaderModule>() else {
        return Err(CompileError::validation("shader module does not belong to Rune's Metal backend"));
    };
    let point = Point { kind: stage.kind, entry: stage.entry, constants: stage.constants };
    compile_shader_with_hooks(shared, shader, point, layout, stage_index, points, hooks)
}

fn compile_shader_with_hooks(
    shared: &Shared,
    shader: &ShaderModule,
    point: Point<'_>,
    layout: &LayoutRaw,
    stage_index: usize,
    points: bool,
    hooks: Option<&WgslCompilerHooks>,
) -> Result<Compiled, CompileError> {
    let resources = &layout.stages[stage_index];
    match shader {
        ShaderModule::Naga(ir) => {
            if !layout.has_binding_arrays() {
                let key = builtin::key(ir, &point, resources, points);
                if let Some(compiled) = builtin::find(shared, &key) {
                    return Ok(compiled);
                }
                builtin::capture(ir, &point, resources, points, &key);
            }
            let parsed = ir.try_parsed_with(hooks).map_err(CompileError::internal)?;
            let Some(hooks) = hooks else {
                return Err(CompileError::internal(missing_wgsl_compiler_error(&ir.label)));
            };
            (hooks.compile_stage)(shared, ir, parsed, &point, layout, stage_index, points)
        }
        ShaderModule::Library { library, entries } => {
            let library = library.as_ref().map_err(|e| CompileError::internal(format!("metallib: {e}")))?;
            if resources.sizes_buffer.is_some() {
                return Err(CompileError::internal("a precompiled library can't read storage buffers' sizes"));
            }
            let (name, workgroup) = match point.entry {
                Some(name) => entries.iter().find(|(n, _)| n == name).ok_or_else(|| CompileError::internal(format!("no entry point {name}")))?,
                None => match entries.as_slice() {
                    [entry] => entry,
                    _ => return Err(CompileError::internal(format!("no single {:?} entry point", point.kind))),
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

/// Translates `point` to MSL `lang`, binding `resources` (without storage binding-array lengths).
pub(super) fn translate(
    ir: &Ir,
    point: &Point<'_>,
    resources: &EntryPointResources,
    points: bool,
    lang: (u8, u8),
) -> Result<Msl, String> {
    translate_with_lengths(ir, point, resources, &BTreeMap::new(), points, lang)
}

/// Translates `point` to MSL `lang`, binding `resources` and storage `binding_array_lengths`.
pub(super) fn translate_with_lengths(
    ir: &Ir,
    point: &Point<'_>,
    resources: &EntryPointResources,
    binding_array_lengths: &BTreeMap<ResourceBinding, u32>,
    points: bool,
    lang: (u8, u8),
) -> Result<Msl, String> {
    translate_with_hooks(ir, point, resources, binding_array_lengths, points, lang, wgsl_compiler_hooks())
}

pub(super) fn translate_with_hooks(
    ir: &Ir,
    point: &Point<'_>,
    resources: &EntryPointResources,
    binding_array_lengths: &BTreeMap<ResourceBinding, u32>,
    points: bool,
    lang: (u8, u8),
    hooks: Option<&WgslCompilerHooks>,
) -> Result<Msl, String> {
    let parsed = ir.try_parsed_with(hooks)?;
    let Some(hooks) = hooks else {
        return Err(missing_wgsl_compiler_error(&ir.label));
    };
    (hooks.translate_raw)(parsed, &ir.checks, point, resources, binding_array_lengths, points, lang)
}

#[cfg(test)]
mod prebuilt_hash_tests {
    use super::{parse_prebuilt_blake3, source_hash};

    #[test]
    fn prebuilt_b3_prefix_matches_blake3_hash_byte_for_byte() {
        let src = crate::mipmap::DOWNSAMPLE_WGSL;
        let expected = rune_core::blake3::hash(src.replace("\r\n", "\n").as_bytes());
        let sentinel = format!("b3:{}", expected.to_hex());
        assert_eq!(source_hash(&sentinel), expected);
        assert_eq!(source_hash(&sentinel).as_bytes(), expected.as_bytes());
        assert_eq!(source_hash(src), expected);

        let upper = format!("b3:{}", expected.to_hex().to_ascii_uppercase());
        assert_eq!(source_hash(&upper), expected);

        let crlf = "struct Foo {\r\n    x: f32,\r\n}\r\n";
        let lf_hash = rune_core::blake3::hash(b"struct Foo {\n    x: f32,\n}\n");
        assert_eq!(source_hash(crlf), lf_hash);
        assert_eq!(source_hash(&format!("b3:{}", lf_hash.to_hex())), lf_hash);
    }

    #[test]
    fn malformed_b3_strings_fall_back_to_raw_hashing() {
        let short = "b3:0123456789abcdef";
        assert!(parse_prebuilt_blake3(short).is_none());
        assert_eq!(source_hash(short), rune_core::blake3::hash(short.as_bytes()));

        let bad_hex = format!("b3:{}z", "0".repeat(63));
        assert!(parse_prebuilt_blake3(&bad_hex).is_none());
        assert_eq!(source_hash(&bad_hex), rune_core::blake3::hash(bad_hex.as_bytes()));

        let too_long = format!("b3:{}", "a".repeat(65));
        assert!(parse_prebuilt_blake3(&too_long).is_none());
        assert_eq!(source_hash(&too_long), rune_core::blake3::hash(too_long.as_bytes()));
    }
}
