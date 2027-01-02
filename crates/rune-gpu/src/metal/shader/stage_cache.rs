//! Bounded per-device LRU cache of runtime-compiled WGSL-to-MSL shader stages.
//!
//! Avoids re-translating WGSL to MSL and invoking `newLibraryWithSource:` when multiple render or
//! compute pipelines share a shader module and layout contract while differing only in pipeline
//! state (blend, depth-stencil, culling, sample count, or vertex buffer stride).

#![forbid(unsafe_code)]

use rune_core::FxHashMap;
use rune_objc::metal::MTLFunction;

use crate::msl_version::encode_msl_version;
use crate::types::ShaderRuntimeChecks;

use super::super::layout::LayoutRaw;
use super::super::{Obj, Shared};
use super::{
    CompileError, Compiled, EntryPointResources, Ir, ParsedIr, Point, ResourceBinding, ShaderStage,
    WgslCompilerHooks,
};

/// Maximum number of compiled `(stage, layout, overrides, ...)` functions retained per device.
pub(in crate::metal) const STAGE_CACHE_CAPACITY: usize = 256;

/// Packs all six [`ShaderRuntimeChecks`] flags into one byte; destructuring without `..` ensures
/// any future flag triggers a compile error until included in the cache key.
pub(super) const fn pack_checks(checks: &ShaderRuntimeChecks) -> u8 {
    let ShaderRuntimeChecks {
        bounds_checks,
        force_loop_bounding,
        ray_query_initialization_tracking,
        task_shader_dispatch_tracking,
        mesh_shader_primitive_indices_clamp,
        int_div_checks,
    } = *checks;
    (bounds_checks as u8)
        | ((force_loop_bounding as u8) << 1)
        | ((ray_query_initialization_tracking as u8) << 2)
        | ((task_shader_dispatch_tracking as u8) << 3)
        | ((mesh_shader_primitive_indices_clamp as u8) << 4)
        | ((int_div_checks as u8) << 5)
}

/// Complete cache key for a single compiled WGSL stage within one owning [`Shared`] device.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct StageCacheKey {
    pub(super) source_hash: [u8; 32],
    pub(super) checks_bits: u8,
    pub(super) stage: ShaderStage,
    pub(super) entry_point: Option<Box<str>>,
    pub(super) constants: Box<[(Box<str>, u64)]>,
    pub(super) resources: EntryPointResources,
    pub(super) immediates_size: u32,
    pub(super) binding_arrays: Box<[(u32, u32, u32)]>,
    pub(super) points: bool,
    pub(super) msl_lang: u16,
    pub(super) compile_fn: usize,
}

impl StageCacheKey {
    pub(super) fn new(
        shared: &Shared,
        ir: &Ir,
        point: &Point<'_>,
        layout: &LayoutRaw,
        stage_index: usize,
        points: bool,
        hooks: &WgslCompilerHooks,
    ) -> Self {
        let constants = if point.constants.is_empty() {
            Box::default()
        } else {
            point
                .constants
                .iter()
                .map(|&(k, v)| (Box::<str>::from(k), v.to_bits()))
                .collect()
        };
        Self {
            source_hash: *ir.hash.as_bytes(),
            checks_bits: pack_checks(&ir.checks),
            stage: point.kind,
            entry_point: point.entry.map(Box::from),
            constants,
            resources: layout.stages[stage_index].clone(),
            immediates_size: layout.immediates,
            binding_arrays: layout.stage_binding_arrays(stage_index),
            points,
            msl_lang: encode_msl_version(shared.msl_lang()),
            compile_fn: hooks.compile_stage as usize,
        }
    }

    pub(super) fn with_msl_lang(mut self, lang: (u8, u8)) -> Self {
        self.msl_lang = encode_msl_version(lang);
        self
    }
}

/// Cached compiled function and its layout-derived runtime metadata.
#[derive(Clone)]
pub(super) struct CachedStage<F = Obj<MTLFunction>> {
    pub(super) function: F,
    pub(super) sized: Box<[(ResourceBinding, u32)]>,
    pub(super) workgroup: [u32; 3],
    pub(super) workgroup_memory: Box<[u32]>,
}

impl CachedStage<Obj<MTLFunction>> {
    pub(super) fn from_compiled(compiled: &Compiled) -> Self {
        let sized = if compiled.sized.is_empty() {
            Box::default()
        } else {
            compiled.sized.clone().into_boxed_slice()
        };
        let workgroup_memory = if compiled.workgroup_memory.is_empty() {
            Box::default()
        } else {
            compiled.workgroup_memory.clone().into_boxed_slice()
        };
        Self {
            function: compiled.function.clone(),
            sized,
            workgroup: compiled.workgroup,
            workgroup_memory,
        }
    }

    pub(super) fn into_compiled(self) -> Compiled {
        Compiled {
            function: self.function,
            sized: self.sized.into_vec(),
            workgroup: self.workgroup,
            workgroup_memory: self.workgroup_memory.into_vec(),
            from_builtin: false,
        }
    }
}

/// Bounded LRU cache of compiled shader stages, parameterized by `F` for pure-Rust unit tests.
pub(in crate::metal) struct StageCache<F = Obj<MTLFunction>> {
    map: FxHashMap<StageCacheKey, (u64, CachedStage<F>)>,
    tick: u64,
    capacity: usize,
    hits: u64,
    misses: u64,
}

impl<F> Default for StageCache<F> {
    fn default() -> Self {
        Self::with_capacity(STAGE_CACHE_CAPACITY)
    }
}

impl<F> StageCache<F> {
    pub(in crate::metal) fn with_capacity(capacity: usize) -> Self {
        Self { map: FxHashMap::default(), tick: 0, capacity, hits: 0, misses: 0 }
    }

    pub(super) fn get(&mut self, key: &StageCacheKey) -> Option<CachedStage<F>>
    where
        F: Clone,
    {
        if let Some((stamp, entry)) = self.map.get_mut(key) {
            self.tick = self.tick.wrapping_add(1);
            *stamp = self.tick;
            self.hits += 1;
            Some(entry.clone())
        } else {
            self.misses += 1;
            None
        }
    }

    /// Inserts `val` under `key`, returning a displaced duplicate or evicted LRU function so the
    /// caller can drop Metal handles outside the cache mutex and inside an `autoreleasepool`.
    pub(super) fn insert(&mut self, key: StageCacheKey, val: CachedStage<F>) -> Option<F> {
        self.tick = self.tick.wrapping_add(1);
        let stamp = self.tick;
        if let Some(slot) = self.map.get_mut(&key) {
            return Some(std::mem::replace(slot, (stamp, val)).1.function);
        }
        if self.capacity == 0 {
            return Some(val.function);
        }
        let evicted = if self.map.len() >= self.capacity {
            self.map
                .iter()
                .min_by_key(|(_, (s, _))| *s)
                .map(|(k, _)| k.clone())
                .and_then(|oldest| self.map.remove(&oldest).map(|(_, v)| v.function))
        } else {
            None
        };
        self.map.insert(key, (stamp, val));
        evicted
    }

    #[cfg(test)]
    pub(in crate::metal) fn stats(&self) -> (u64, u64, usize) {
        (self.hits, self.misses, self.map.len())
    }
}

/// Validates that every `@group/@binding` statically used by `point` exists in `layout`, is visible
/// to `point.kind`, and has a compatible type before consulting the stage cache (whose key only
/// records assigned Metal slot indices and mutability, not full `BindingType`).
#[cfg(feature = "metal-wgsl-compiler")]
fn validate_stage_layout(
    parsed: &ParsedIr,
    point: &Point<'_>,
    layout: &LayoutRaw,
) -> Result<(), CompileError> {
    let stage = match point.kind {
        ShaderStage::Vertex => crate::wgsl_hooks::HookShaderStage::Vertex,
        ShaderStage::Fragment => crate::wgsl_hooks::HookShaderStage::Fragment,
        ShaderStage::Compute => crate::wgsl_hooks::HookShaderStage::Compute,
    };
    crate::wgsl_hooks::validate_parsed_stage_bindings(parsed, stage, point.entry, |group| {
        let idx = group as usize;
        layout.group_required(idx).then(|| layout.group_entries(idx)).flatten().map(|e| e.as_ref())
    })
    .map_err(CompileError::validation)
}

/// Looks up `point` in `shared.stage_cache`, compiling outside the cache lock on miss and caching
/// only successful results (with `msl_lang` refreshed in case compilation lowered `shared.msl`).
#[allow(clippy::too_many_arguments)]
pub(super) fn compile_cached(
    shared: &Shared,
    ir: &Ir,
    parsed: &ParsedIr,
    point: &Point<'_>,
    layout: &LayoutRaw,
    stage_index: usize,
    points: bool,
    hooks: &WgslCompilerHooks,
) -> Result<Compiled, CompileError> {
    #[cfg(feature = "metal-wgsl-compiler")]
    validate_stage_layout(parsed, point, layout)?;
    let key = StageCacheKey::new(shared, ir, point, layout, stage_index, points, hooks);
    let hit = shared.stage_cache.lock().get(&key);
    if let Some(cached) = hit {
        return Ok(cached.into_compiled());
    }
    let compiled = (hooks.compile_stage)(shared, ir, parsed, point, layout, stage_index, points)?;
    let key = key.with_msl_lang(shared.msl_lang());
    let entry = CachedStage::from_compiled(&compiled);
    let evicted = shared.stage_cache.lock().insert(key, entry);
    if let Some(evicted) = evicted {
        rune_objc::autoreleasepool(|| drop(evicted));
    }
    Ok(compiled)
}

#[cfg(test)]
#[path = "stage_cache_tests.rs"]
mod tests;
