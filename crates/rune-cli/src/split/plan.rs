//! Per-module import/export/element/data planning for `main`, `shared`, and feature chunks.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use wasmparser::{BinaryReader, ExternalKind, GlobalType, MemoryType, Operator, OperatorsReader, RelocationType, TableType};

use crate::CliError;
use crate::args::error_fmt;
use crate::split::abi::{
    MAIN_IMPORT_MODULE, MAIN_MODULE_NAME, SHARED_CHUNK_NAME, SHARED_IMPORT_MODULE,
};
use crate::split::bridge::{
    GENERIC_WRAPPER_PREFIX, HOST_BRIDGE_PREFIX, ImporterCounts, MAIN_FUNC_BRIDGE_PREFIX,
    MAIN_GLOBAL_BRIDGE_PREFIX, ModuleStampCursor, SHARED_FUNC_BRIDGE_PREFIX,
    count_generic_wrapper_ranks, next_bridge_name, rank_by_symbol, rank_host_imports,
};
use crate::split::dense::{DenseBitSet, DenseMap, SlotMap, check_dense_index, checked_dense_value};
use crate::split::graph::{Owner, OwnerSlot, WbindgenDescriptors, func_slot};
use crate::split::names::DenseNames;
use crate::split::reloc::{LinkingSymbol, ParsedDataKind, ParsedModule, ParsedTable};

const SPLIT_GUARD_PREFIX: &str = "__rune_split_guard_";

/// Planned forwarding wrapper thunk emitted in `main` for a host import or `wasm-bindgen` generic
/// import shim so `wasm-bindgen`'s call-site rewrites run on a defined local function body.
#[derive(Debug, Clone)]
pub struct PlannedExportWrapper {
    pub export_name: String,
    pub target_input_func: u32,
}

/// Planned function import for an emitted module.
#[derive(Debug, Clone)]
pub struct PlannedFuncImport {
    pub input_func_idx: u32,
    pub module: String,
    pub name: String,
    pub input_type_idx: u32,
}

/// Planned global import for an emitted module.
#[derive(Debug, Clone)]
pub struct PlannedGlobalImport {
    pub input_global_idx: u32,
    pub module: String,
    pub name: String,
    pub ty: GlobalType,
}

/// Target of a planned export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedExportTarget {
    Func(u32),
    Wrapper(usize),
    Table(u32),
    Memory(u32),
    Global(u32),
    Tag(u32),
}

/// Target placed into an active `Table(0)` element slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedElemTarget {
    Func(u32),
    Wrapper(usize),
}

/// Planned export for an emitted module.
#[derive(Debug, Clone)]
pub struct PlannedExport {
    pub name: String,
    pub target: PlannedExportTarget,
}

/// Complete emission plan for one output WebAssembly module (`main`, `shared`, or feature chunk).
#[derive(Debug, Clone)]
pub struct ModulePlan {
    pub name: String,
    pub owner: Owner,
    pub imported_funcs: Vec<PlannedFuncImport>,
    pub imported_globals: Vec<PlannedGlobalImport>,
    pub import_memory: Option<(String, String, MemoryType)>,
    pub define_memory: Option<MemoryType>,
    pub import_table: Option<(String, String, TableType)>,
    pub define_table: Option<ParsedTable>,
    pub defined_globals: Vec<u32>,
    pub defined_funcs: Vec<u32>,
    pub trampolines: Vec<(u32, u32)>,
    pub export_wrappers: Vec<PlannedExportWrapper>,
    pub exports: Vec<PlannedExport>,
    pub start_func: Option<u32>,
    pub active_elements: Vec<(u32, PlannedElemTarget)>,
    pub data_segments: Vec<u32>,
    pub manifest_imports: Vec<String>,
    pub split_point_symbols: Vec<String>,
    /// Complete function-index -> table-0 slot map for relocation patching.
    pub all_table_slots: Arc<DenseMap>,
}

pub(crate) struct ExportMaps {
    pub main_exports: Vec<PlannedExport>,
    pub main_export_wrappers: Vec<PlannedExportWrapper>,
    pub main_func_names: DenseNames,
    pub main_global_names: DenseNames,
    pub shared_exports: Vec<PlannedExport>,
    pub shared_func_names: DenseNames,
}

pub(super) struct ChunkBuildCtx<'a> {
    pub module: &'a ParsedModule,
    pub wbg: &'a WbindgenDescriptors,
    pub existing_slots: &'a SlotMap,
    pub shared_indirect_types: &'a DenseBitSet,
    pub all_table_slots: &'a Arc<DenseMap>,
    pub func_slots: &'a [OwnerSlot],
    pub data_slots: &'a [OwnerSlot],
    pub dispatch_slots: &'a DenseMap,
    pub main_func_exports: &'a DenseNames,
    pub main_global_exports: &'a DenseNames,
    pub shared_func_exports: &'a DenseNames,
    pub table_type: TableType,
}

pub(super) fn plan_cross_module_exports(
    module: &ParsedModule,
    split_func_set: &DenseBitSet,
    wbg: &WbindgenDescriptors,
    func_slots: &[OwnerSlot],
    shared_funcs: &[u32],
    chunk_funcs: &[u32],
) -> Result<ExportMaps, CliError> {
    let total_funcs = module.total_funcs() as usize;
    let total_globals = module.num_imported_globals as usize + module.defined_globals.len();
    let (mut main_needed_funcs, mut main_needed_hosts, mut main_needed_globals, mut shared_needed_funcs) =
        (DenseBitSet::new(), DenseBitSet::new(), DenseBitSet::new(), DenseBitSet::new());
    let (mut func_importers, mut global_importers, mut stamp_cursor) = (
        ImporterCounts::with_limit(total_funcs),
        ImporterCounts::with_limit(total_globals),
        ModuleStampCursor::new(),
    );

    for &f in shared_funcs.iter().chain(chunk_funcs) {
        if let Some(off) = module.defined_func_offset(f) {
            let body = &module.bodies[off];
            let caller_slot = func_slot(module.num_imported_funcs, func_slots, f);
            let stamp = stamp_cursor.stamp_for(caller_slot);
            for &callee in module.edges.direct_funcs(&body.direct_funcs) {
                if callee < module.num_imported_funcs {
                    if wbg.marker_imports.contains(callee) {
                        let caller = module.func_names.get(f).unwrap_or("<unnamed>");
                        let marker = module.imported_func(callee).map(|(i, _)| i.name.as_str()).unwrap_or("<unknown>");
                        return Err(error_fmt(format_args!(
                            "split-chunk function `{caller}` (index {f}) references compile-time `__wbindgen_placeholder__::{marker}` marker import (index {callee}), which cannot be referenced across split-module boundaries"
                        )));
                    }
                    main_needed_hosts.insert(callee);
                    func_importers.record(callee, stamp);
                } else if !wbg.pure_describe_funcs.contains(callee) {
                    match func_slot(module.num_imported_funcs, func_slots, callee) {
                        OwnerSlot::Main => {
                            main_needed_funcs.insert(callee);
                            func_importers.record(callee, stamp);
                        }
                        OwnerSlot::Shared if caller_slot != OwnerSlot::Shared => {
                            shared_needed_funcs.insert(callee);
                            func_importers.record(callee, stamp);
                        }
                        _ => {}
                    }
                }
            }
            let used_globals = module.edges.used_globals(&body.used_globals);
            insert_checked_globals(module, used_globals, &mut main_needed_globals)?;
            global_importers.record_all(used_globals, stamp);
        }
    }

    let (mut used_main, mut main_exports, mut main_export_wrappers) =
        (HashSet::new(), Vec::new(), Vec::new());
    let (mut main_func_names, mut main_global_names) =
        (DenseNames::with_limit(total_funcs), DenseNames::with_limit(total_globals));

    for exp in &module.exports {
        if (exp.kind == ExternalKind::Func && split_func_set.contains(exp.index))
            || (exp.kind == ExternalKind::Global && exp.name.starts_with(SPLIT_GUARD_PREFIX))
        {
            continue;
        }
        let target = match exp.kind {
            ExternalKind::Func => PlannedExportTarget::Func(exp.index),
            ExternalKind::Table => PlannedExportTarget::Table(exp.index),
            ExternalKind::Memory => PlannedExportTarget::Memory(exp.index),
            ExternalKind::Global => PlannedExportTarget::Global(exp.index),
            ExternalKind::Tag => PlannedExportTarget::Tag(exp.index),
        };
        if used_main.insert(exp.name.clone()) {
            // Do not pre-seed `main_func_names` from `module.exports`: `wasm-bindgen`'s
            // `unexport_intrinsics` deletes/rewrites exports such as `__wbindgen_free`, so chunks
            // always bind dedicated `_m*` / `_w*` / `_h*` (or index-fallback) exports instead.
            if let PlannedExportTarget::Global(i) = target {
                main_global_names.or_insert_with(i, || exp.name.clone());
            }
            main_exports.push(PlannedExport { name: exp.name.clone(), target });
        }
    }

    if module.primary_memory_type().is_some() && used_main.insert("memory".into()) {
        main_exports.push(PlannedExport { name: "memory".into(), target: PlannedExportTarget::Memory(0) });
    }
    if used_main.insert("__indirect_function_table".into()) {
        main_exports.push(PlannedExport {
            name: "__indirect_function_table".into(),
            target: PlannedExportTarget::Table(0),
        });
    }
    for (g_idx, g_name) in module.global_names.iter() {
        if g_name == "__stack_pointer"
            && !main_global_names.contains_key(g_idx)
            && used_main.insert("__stack_pointer".into())
        {
            main_global_names.insert(g_idx, "__stack_pointer".into());
            main_exports.push(PlannedExport {
                name: "__stack_pointer".into(),
                target: PlannedExportTarget::Global(g_idx),
            });
        }
    }
    let (mut next_h_rank, mut next_w_rank, mut next_m_rank, mut next_g_rank) = (0u32, 0, 0, 0);
    for (f, key) in rank_host_imports(module, &main_needed_hosts, &func_importers) {
        let name = next_bridge_name(HOST_BRIDGE_PREFIX, key.is_some(), &mut next_h_rank, "__rune_host_", f, &mut used_main);
        let w_idx = main_export_wrappers.len();
        main_export_wrappers.push(PlannedExportWrapper { export_name: name.clone(), target_input_func: f });
        main_func_names.insert(f, name.clone());
        main_exports.push(PlannedExport { name, target: PlannedExportTarget::Wrapper(w_idx) });
    }
    for f in rank_by_symbol(&main_needed_funcs, &module.func_names, &func_importers) {
        if !main_func_names.contains_key(f) {
            let has_name = module.func_names.get(f).is_some();
            if wbg.generic_import_shims.contains(f) {
                let name = next_bridge_name(GENERIC_WRAPPER_PREFIX, has_name, &mut next_w_rank, "__rune_gen_", f, &mut used_main);
                let w_idx = main_export_wrappers.len();
                main_export_wrappers.push(PlannedExportWrapper { export_name: name.clone(), target_input_func: f });
                main_func_names.insert(f, name.clone());
                main_exports.push(PlannedExport { name, target: PlannedExportTarget::Wrapper(w_idx) });
                continue;
            }
            let name = next_bridge_name(MAIN_FUNC_BRIDGE_PREFIX, has_name, &mut next_m_rank, "__rune_main_fn_", f, &mut used_main);
            main_func_names.insert(f, name.clone());
            main_exports.push(PlannedExport { name, target: PlannedExportTarget::Func(f) });
        }
    }
    for g in rank_by_symbol(&main_needed_globals, &module.global_names, &global_importers) {
        if !main_global_names.contains_key(g) {
            let has_name = module.global_names.get(g).is_some();
            let name = next_bridge_name(MAIN_GLOBAL_BRIDGE_PREFIX, has_name, &mut next_g_rank, "__rune_main_global_", g, &mut used_main);
            main_global_names.insert(g, name.clone());
            main_exports.push(PlannedExport { name, target: PlannedExportTarget::Global(g) });
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut main_exports, |a, b| a.name < b.name);

    let (mut used_shared, mut shared_func_names, mut shared_exports, mut next_s_rank) =
        (HashSet::new(), DenseNames::with_limit(total_funcs), Vec::new(), 0u32);
    for f in rank_by_symbol(&shared_needed_funcs, &module.func_names, &func_importers) {
        let has_name = module.func_names.get(f).is_some();
        let name = next_bridge_name(SHARED_FUNC_BRIDGE_PREFIX, has_name, &mut next_s_rank, "__rune_shared_fn_", f, &mut used_shared);
        shared_func_names.insert(f, name.clone());
        shared_exports.push(PlannedExport { name, target: PlannedExportTarget::Func(f) });
    }
    rune_core::sort::small_sort_unstable_by(&mut shared_exports, |a, b| a.name < b.name);

    Ok(ExportMaps {
        main_exports,
        main_export_wrappers,
        main_func_names,
        main_global_names,
        shared_exports,
        shared_func_names,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_main_plan(
    module: &ParsedModule,
    main_funcs: &[u32],
    main_data: &[u32],
    exports: Vec<PlannedExport>,
    mut export_wrappers: Vec<PlannedExportWrapper>,
    wbg: &WbindgenDescriptors,
    existing_slots: &SlotMap,
    all_table_slots: &Arc<DenseMap>,
    func_slots: &[OwnerSlot],
    dispatch_slots: &DenseMap,
    table_type: TableType,
) -> Result<ModulePlan, CliError> {
    let (mut host_funcs, mut trampolines) = (DenseBitSet::new(), DenseBitSet::new());
    let mut record_func = |f: u32| {
        if f < module.num_imported_funcs { host_funcs.insert(f); }
        else if dispatch_slots.contains_key(f) { trampolines.insert(f); }
    };
    for &f in main_funcs {
        if let Some(off) = module.defined_func_offset(f) {
            for &callee in module.edges.direct_funcs(&module.bodies[off].direct_funcs) {
                record_func(callee);
            }
        }
    }
    for &d in main_data {
        for r in &module.data_segments[d as usize].relocs {
            if matches!(
                r.entry.ty,
                RelocationType::FunctionIndexI32
                    | RelocationType::FunctionOffsetI32
                    | RelocationType::FunctionOffsetI64
            ) && let Some(LinkingSymbol::Func { index, .. }) =
                module.linking.symbols.get(r.entry.index as usize)
            {
                record_func(*index);
            }
        }
    }
    for exp in &exports {
        if let PlannedExportTarget::Func(f) = exp.target {
            if f < module.num_imported_funcs {
                host_funcs.insert(f);
            }
        }
    }
    for wrapper in &export_wrappers {
        if wrapper.target_input_func < module.num_imported_funcs {
            host_funcs.insert(wrapper.target_input_func);
        }
    }
    let (import_table, define_table) = match module.primary_table_type() {
        Some((true, Some(imp), _)) => (Some((imp.module.clone(), imp.name.clone(), table_type)), None),
        Some((false, _, _)) => (None, Some(ParsedTable {
            ty: table_type,
            init_expr: module.defined_tables.first().and_then(|t| t.init_expr.clone()),
        })),
        _ => (None, Some(ParsedTable { ty: table_type, init_expr: None })),
    };
    let defined_globals = collect_kept_main_globals(
        module, main_funcs, main_data, &exports, define_table.as_ref().and_then(|t| t.init_expr.as_deref()),
    )?;
    for &g_idx in &defined_globals {
        let g = &module.defined_globals[(g_idx - module.num_imported_globals) as usize];
        host_funcs.extend(g.init_funcs.iter().copied().filter(|&f| f < module.num_imported_funcs));
    }

    // `main` element segments NEVER reference unloaded chunk/shared functions or compile-time
    // `wasm-bindgen` descriptors (which `--keep-lld-exports` would otherwise keep GC-rooted).
    // If a generic import shim's slot is referenced outside descriptor functions or from data,
    // keep the slot populated via a forwarding wrapper thunk so `wasm-bindgen` rewrites its call.
    let (mut active_elements, total_funcs, mut wrapper_by_func) =
        (Vec::new(), module.total_funcs() as usize, DenseMap::new());
    let is_shim = |f| wbg.generic_import_shims.contains(f) && wbg.runtime_table_referenced_shims.contains(f);
    if !wbg.runtime_table_referenced_shims.is_empty() && !existing_slots.is_empty() {
        for (idx, w) in export_wrappers.iter().enumerate() {
            if is_shim(w.target_input_func) && !wrapper_by_func.contains_key(w.target_input_func) {
                check_dense_index(w.target_input_func, total_funcs, "export wrapper function")?;
                wrapper_by_func.insert(w.target_input_func, checked_dense_value(idx, "export wrapper")?);
            }
        }
        let mut table_only = DenseBitSet::new();
        for (_, func_idx) in existing_slots.iter() {
            if is_shim(func_idx) && !wrapper_by_func.contains_key(func_idx) {
                check_dense_index(func_idx, total_funcs, "export wrapper function")?;
                table_only.insert(func_idx);
            }
        }
        if !table_only.is_empty() {
            let mut next_w_rank = count_generic_wrapper_ranks(export_wrappers.iter().map(|w| w.export_name.as_str()));
            let mut used: HashSet<String> = exports
                .iter()
                .map(|e| e.name.clone())
                .chain(export_wrappers.iter().map(|w| w.export_name.clone()))
                .collect();
            for func_idx in rank_by_symbol(&table_only, &module.func_names, &ImporterCounts::new()) {
                let idx = export_wrappers.len();
                wrapper_by_func.insert(func_idx, checked_dense_value(idx, "export wrapper")?);
                let has_name = module.func_names.get(func_idx).is_some();
                let export_name = next_bridge_name(GENERIC_WRAPPER_PREFIX, has_name, &mut next_w_rank, "__rune_gen_", func_idx, &mut used);
                export_wrappers.push(PlannedExportWrapper { export_name, target_input_func: func_idx });
            }
        }
    }
    for (slot, func_idx) in existing_slots.iter() {
        if is_shim(func_idx) {
            let Some(w_idx) = wrapper_by_func.get(func_idx) else {
                unreachable!("table-referenced generic import shim registered before element emission");
            };
            active_elements.push((slot, PlannedElemTarget::Wrapper(w_idx as usize)));
            continue;
        }
        if wbg.is_compile_time_descriptor(func_idx) || wbg.marker_imports.contains(func_idx) {
            continue;
        }
        if func_idx < module.num_imported_funcs || func_slot(module.num_imported_funcs, func_slots, func_idx) == OwnerSlot::Main {
            if func_idx < module.num_imported_funcs {
                host_funcs.insert(func_idx);
            }
            active_elements.push((slot, PlannedElemTarget::Func(func_idx)));
        }
    }

    let mut imported_funcs = collect_host_func_imports(module, &host_funcs);
    rune_core::sort::small_sort_unstable_by(&mut imported_funcs, |a, b| {
        (&a.module, &a.name, a.input_func_idx) < (&b.module, &b.name, b.input_func_idx)
    });
    let imported_globals: Vec<PlannedGlobalImport> = (0..module.num_imported_globals)
        .filter_map(|g| {
            module.imported_global(g).map(|(imp, ty)| PlannedGlobalImport {
                input_global_idx: g,
                module: imp.module.clone(),
                name: imp.name.clone(),
                ty,
            })
        })
        .collect();

    let (import_memory, define_memory) = match module.primary_memory_type() {
        Some((true, Some(imp), mem)) => (Some((imp.module.clone(), imp.name.clone(), mem)), None),
        Some((false, _, mem)) => (None, Some(mem)),
        _ => (None, None),
    };
    let mut manifest_imports: BTreeSet<String> = imported_funcs
        .iter()
        .map(|i| i.module.clone())
        .chain(imported_globals.iter().map(|g| g.module.clone()))
        .collect();
    if let Some((m, _, _)) = &import_memory {
        manifest_imports.insert(m.clone());
    }

    Ok(ModulePlan {
        name: MAIN_MODULE_NAME.into(),
        owner: Owner::Main,
        imported_funcs,
        imported_globals,
        import_memory,
        define_memory,
        import_table,
        define_table,
        defined_globals,
        defined_funcs: main_funcs.to_vec(),
        trampolines: trampolines.iter().filter_map(|c| dispatch_slots.get(c).map(|s| (c, s))).collect(),
        export_wrappers,
        exports,
        start_func: module.start_func.filter(|&f| func_slot(module.num_imported_funcs, func_slots, f) == OwnerSlot::Main),
        active_elements,
        data_segments: main_data.to_vec(),
        manifest_imports: manifest_imports.into_iter().collect(),
        split_point_symbols: Vec::new(),
        all_table_slots: Arc::clone(all_table_slots),
    })
}

pub(super) fn build_chunk_plan(
    ctx: &ChunkBuildCtx<'_>,
    name: &str,
    owner_slot: OwnerSlot,
    owned_funcs: &[u32],
    owned_data: &[u32],
    exports: Vec<PlannedExport>,
    split_point_symbols: Vec<String>,
) -> Result<ModulePlan, CliError> {
    let owner = match owner_slot {
        OwnerSlot::Shared => Owner::Shared,
        OwnerSlot::Chunk(_) => Owner::Chunk(name.into()),
        _ => return Err(error_fmt(format_args!("invalid chunk owner for `{name}`"))),
    };
    let (module, imported) = (ctx.module, ctx.module.num_imported_funcs);
    let (mut main_funcs, mut shared_funcs) = (DenseBitSet::new(), DenseBitSet::new());
    let (mut trampolines, mut needed_globals) = (DenseBitSet::new(), DenseBitSet::new());
    let mut needs_memory = owned_data
        .iter()
        .any(|&d| matches!(module.data_segments[d as usize].kind, ParsedDataKind::Active { .. }));
    let mut needs_table = false;
    let mut refs_shared_symbol = false;

    for &f in owned_funcs {
        if let Some(off) = module.defined_func_offset(f) {
            let body = &module.bodies[off];
            needs_memory |= body.uses_memory;
            needs_table |= !body.used_tables.is_empty();
            insert_checked_globals(module, module.edges.used_globals(&body.used_globals), &mut needed_globals)?;
            for &callee in module.edges.direct_funcs(&body.direct_funcs) {
                if ctx.wbg.pure_describe_funcs.contains(callee) {
                    continue;
                }
                if callee < imported {
                    // Route host imports through `main` exports (`_h*` / `__rune_host_<idx>`).
                    main_funcs.insert(callee);
                } else {
                    match func_slot(imported, ctx.func_slots, callee) {
                        s if s == owner_slot => {}
                        OwnerSlot::Main => { main_funcs.insert(callee); }
                        OwnerSlot::Shared => { shared_funcs.insert(callee); }
                        _ if ctx.dispatch_slots.contains_key(callee) => { trampolines.insert(callee); needs_table = true; }
                        _ => {}
                    }
                }
            }
            if owner_slot != OwnerSlot::Shared && !refs_shared_symbol {
                refs_shared_symbol = module.edges.used_data(&body.used_data).iter()
                    .any(|&d| ctx.data_slots.get(d as usize) == Some(&OwnerSlot::Shared))
                    || module.edges.indirect_call_types(&body.indirect_call_types).iter()
                        .any(|&ty_idx| ctx.shared_indirect_types.contains(ty_idx));
                if refs_shared_symbol { continue; }
                for reloc in &body.relocs {
                    if !matches!(
                        reloc.entry.ty,
                        RelocationType::TypeIndexLeb
                            | RelocationType::TableNumberLeb
                            | RelocationType::SectionOffsetI32
                    ) {
                        match module.linking.symbols.get(reloc.entry.index as usize) {
                            Some(LinkingSymbol::Data { symbol: Some(def), .. })
                                if ctx.data_slots.get(def.index as usize) == Some(&OwnerSlot::Shared) =>
                            {
                                refs_shared_symbol = true;
                            }
                            Some(LinkingSymbol::Func { index, .. })
                                if func_slot(imported, ctx.func_slots, *index) == OwnerSlot::Shared =>
                            {
                                refs_shared_symbol = true;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    if owner_slot != OwnerSlot::Shared && !refs_shared_symbol {
        for &d in owned_data {
            for reloc in &module.data_segments[d as usize].relocs {
                match module.linking.symbols.get(reloc.entry.index as usize) {
                    Some(LinkingSymbol::Data { symbol: Some(def), .. })
                        if ctx.data_slots.get(def.index as usize) == Some(&OwnerSlot::Shared) =>
                    {
                        refs_shared_symbol = true;
                    }
                    Some(LinkingSymbol::Func { index, .. })
                        if func_slot(imported, ctx.func_slots, *index) == OwnerSlot::Shared =>
                    {
                        refs_shared_symbol = true;
                    }
                    _ => {}
                }
            }
        }
    }

    let mut active_map = SlotMap::new(ctx.existing_slots.limit);
    for (slot, func_idx) in ctx.existing_slots.iter() {
        if ctx.wbg.is_compile_time_descriptor(func_idx) {
            continue;
        }
        if func_slot(imported, ctx.func_slots, func_idx) == owner_slot {
            active_map.insert(slot, func_idx);
        }
    }
    for (func_idx, slot) in ctx.dispatch_slots.iter() {
        if func_slot(imported, ctx.func_slots, func_idx) == owner_slot {
            active_map.insert(slot, func_idx);
        }
    }
    needs_table |= !active_map.is_empty();

    let mut imported_funcs = Vec::new();
    for f in main_funcs {
        imported_funcs.push(PlannedFuncImport {
            input_func_idx: f,
            module: MAIN_IMPORT_MODULE.into(),
            name: ctx
                .main_func_exports
                .get(f)
                .map_or_else(|| format!("__rune_main_fn_{f}"), str::to_string),
            input_type_idx: module.func_type_index(f)?,
        });
    }
    for f in shared_funcs {
        imported_funcs.push(PlannedFuncImport {
            input_func_idx: f,
            module: SHARED_IMPORT_MODULE.into(),
            name: ctx
                .shared_func_exports
                .get(f)
                .map_or_else(|| format!("__rune_shared_fn_{f}"), str::to_string),
            input_type_idx: module.func_type_index(f)?,
        });
    }
    rune_core::sort::small_sort_unstable_by(&mut imported_funcs, |a, b| {
        (&a.module, &a.name, a.input_func_idx) < (&b.module, &b.name, b.input_func_idx)
    });

    let mut imported_globals: Vec<PlannedGlobalImport> = needed_globals
        .into_iter()
        .filter_map(|g| {
            module.global_type(g).map(|ty| PlannedGlobalImport {
                input_global_idx: g,
                module: MAIN_IMPORT_MODULE.into(),
                name: ctx
                    .main_global_exports
                    .get(g)
                    .map_or_else(|| format!("__rune_main_global_{g}"), str::to_string),
                ty,
            })
        })
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut imported_globals, |a, b| {
        (&a.module, &a.name, a.input_global_idx) < (&b.module, &b.name, b.input_global_idx)
    });

    let import_memory = needs_memory
        .then(|| module.primary_memory_type())
        .flatten()
        .map(|(_, _, mem)| (MAIN_IMPORT_MODULE.into(), "memory".into(), mem));
    let import_table = needs_table
        .then(|| (MAIN_IMPORT_MODULE.into(), "__indirect_function_table".into(), ctx.table_type));

    let manifest_imports = collect_chunk_manifest_imports(
        &imported_funcs,
        &imported_globals,
        import_memory.is_some() || import_table.is_some(),
        refs_shared_symbol,
    );

    Ok(ModulePlan {
        name: name.into(),
        owner,
        imported_funcs,
        imported_globals,
        import_memory,
        define_memory: None,
        import_table,
        define_table: None,
        defined_globals: Vec::new(),
        defined_funcs: owned_funcs.to_vec(),
        trampolines: trampolines.iter().filter_map(|c| ctx.dispatch_slots.get(c).map(|s| (c, s))).collect(),
        export_wrappers: Vec::new(),
        exports,
        start_func: None,
        active_elements: active_map
            .iter()
            .map(|(slot, f)| (slot, PlannedElemTarget::Func(f)))
            .collect(),
        data_segments: owned_data.to_vec(),
        manifest_imports,
        split_point_symbols,
        all_table_slots: Arc::clone(ctx.all_table_slots),
    })
}

fn insert_checked_globals(
    module: &ParsedModule,
    globals: &[u32],
    out: &mut DenseBitSet,
) -> Result<(), CliError> {
    let total_globals = module.num_imported_globals as usize + module.defined_globals.len();
    for &g in globals {
        check_dense_index(g, total_globals, "global")?;
        out.insert(g);
    }
    Ok(())
}

fn collect_host_func_imports(
    module: &ParsedModule,
    funcs: &DenseBitSet,
) -> Vec<PlannedFuncImport> {
    funcs
        .iter()
        .filter_map(|f| {
            module.imported_func(f).map(|(imp, ty_idx)| PlannedFuncImport {
                input_func_idx: f,
                module: imp.module.clone(),
                name: imp.name.clone(),
                input_type_idx: ty_idx,
            })
        })
        .collect()
}

fn collect_chunk_manifest_imports(
    funcs: &[PlannedFuncImport],
    globals: &[PlannedGlobalImport],
    uses_main_mem_or_tab: bool,
    refs_shared_data: bool,
) -> Vec<String> {
    let (mut uses_main, mut uses_shared, mut external) =
        (uses_main_mem_or_tab, refs_shared_data, BTreeSet::new());
    for m in funcs
        .iter()
        .map(|i| i.module.as_str())
        .chain(globals.iter().map(|g| g.module.as_str()))
    {
        if m == MAIN_IMPORT_MODULE {
            uses_main = true;
        } else if m == SHARED_IMPORT_MODULE {
            uses_shared = true;
        } else {
            external.insert(m.to_string());
        }
    }
    let mut out = Vec::new();
    if uses_main {
        out.push(MAIN_MODULE_NAME.into());
    }
    if uses_shared {
        out.push(SHARED_CHUNK_NAME.into());
    }
    out.extend(external);
    out
}

fn collect_kept_main_globals(
    module: &ParsedModule, main_funcs: &[u32], main_data: &[u32],
    exports: &[PlannedExport], table_init_expr: Option<&[u8]>,
) -> Result<Vec<u32>, CliError> {
    let (base, total_def) = (module.num_imported_globals, module.defined_globals.len() as u32);
    let total = base as usize + module.defined_globals.len();
    let mut guards = DenseBitSet::new();
    for exp in &module.exports {
        if exp.kind == ExternalKind::Global && exp.name.starts_with(SPLIT_GUARD_PREFIX) && exp.index >= base && (exp.index as usize) < total {
            guards.insert(exp.index);
        }
    }
    if guards.is_empty() { return Ok((0..total_def).map(|i| base + i).collect()); }
    let (mut kept, mut work, mut min_prunable) = (DenseBitSet::with_capacity_bits(total), Vec::new(), base);
    let push = |g: u32, kept: &mut DenseBitSet, work: &mut Vec<u32>| {
        if g >= base && (g as usize) < total && kept.insert(g) { work.push(g); }
    };
    for i in 0..total_def {
        if !guards.contains(base + i) { push(base + i, &mut kept, &mut work); }
    }
    for exp in exports {
        if let PlannedExportTarget::Global(g) = exp.target { push(g, &mut kept, &mut work); }
    }
    for &f in main_funcs {
        let Some(off) = module.defined_func_offset(f) else { continue };
        let body = &module.bodies[off];
        for &g in module.edges.used_globals(&body.used_globals) { push(g, &mut kept, &mut work); }
        for r in &body.relocs {
            if let Some(g) = global_reloc_target(module, r.entry.ty, r.entry.index) { push(g, &mut kept, &mut work); }
        }
    }
    // Dynamic active data offsets and table init exprs are copied verbatim without global remapping,
    // so pin every defined global at or below any defined global they read to avoid shifting indices.
    let mut raw_exprs: Vec<(&[u8], bool)> = table_init_expr.into_iter().map(|e| (e, true)).collect();
    for &d in main_data {
        let seg = &module.data_segments[d as usize];
        for r in &seg.relocs {
            if let Some(g) = global_reloc_target(module, r.entry.ty, r.entry.index) { push(g, &mut kept, &mut work); }
        }
        if let ParsedDataKind::Active { offset_expr, offset_const, .. } = &seg.kind {
            raw_exprs.push((offset_expr.as_slice(), offset_const.is_none()));
        }
    }
    for (expr, unremapped) in raw_exprs {
        visit_const_expr_globals(expr, 0, |g| {
            push(g, &mut kept, &mut work);
            if unremapped && g >= base && (g as usize) < total { min_prunable = min_prunable.max(g.saturating_add(1)); }
        })?;
    }
    for g in base..min_prunable.min(base.saturating_add(total_def)) { push(g, &mut kept, &mut work); }
    while let Some(g) = work.pop() {
        let range = &module.defined_globals[(g - base) as usize].init_expr_range;
        visit_const_expr_globals(&module.raw[range.clone()], range.start, |r| push(r, &mut kept, &mut work))?;
    }
    Ok((0..total_def).map(|i| base + i).filter(|&g| kept.contains(g)).collect())
}

fn global_reloc_target(module: &ParsedModule, ty: RelocationType, sym_idx: u32) -> Option<u32> {
    if !matches!(ty, RelocationType::GlobalIndexLeb | RelocationType::GlobalIndexI32) { return None; }
    match module.linking.symbols.get(sym_idx as usize) {
        Some(LinkingSymbol::Global { index, .. }) => Some(*index),
        _ => None,
    }
}

fn visit_const_expr_globals(bytes: &[u8], offset: usize, mut visit: impl FnMut(u32)) -> Result<(), CliError> {
    for op in OperatorsReader::new(BinaryReader::new(bytes, offset)) {
        match op.map_err(|e| error_fmt(format_args!("invalid const expr: {e}")))? {
            Operator::GlobalGet { global_index } | Operator::GlobalSet { global_index } => visit(global_index),
            _ => {}
        }
    }
    Ok(())
}
